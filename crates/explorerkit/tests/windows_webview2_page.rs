#[cfg(not(target_os = "windows"))]
fn main() {}

#[cfg(target_os = "windows")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--detect-evergreen")
    {
        let installed = explorerkit::webview::windows::is_webview2_runtime_installed()?;
        println!("{installed}");
        return Ok(());
    }
    page::run()
}

#[cfg(target_os = "windows")]
mod page {
    use std::{
        error::Error,
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        num::NonZeroIsize,
        sync::{Arc, Mutex},
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use explorerkit::{
        controls::SimpleDialogKind,
        input::{
            HostInputEvent, PointerButton, PointerButtonAction, PointerInputEvent,
            PointerScrollMode,
        },
        webview::{windows::WindowsWebView2Host, UserAgent},
        HostEvent, HostSurface, LoadStatusKind, Runtime, SessionHandle, SurfacePoint, SurfaceSize,
        SurfaceViewport, WebViewHandle,
    };
    use windows::{
        core::{w, BOOL},
        Win32::{
            Foundation::{HWND, LPARAM, RECT, WPARAM},
            UI::WindowsAndMessaging::*,
        },
    };

    // A title acknowledgement comes from the loaded document, including the edited input value.
    const HTML: &str = r#"<!doctype html><meta charset=utf-8><style>
        body,input{margin:0;width:100vw;height:100vh;box-sizing:border-box}
        </style><input id=f><script>
        function report(s){document.title=location.pathname+' '+s}
        function size(){report(Math.round(innerWidth*devicePixelRatio)+'x'+Math.round(innerHeight*devicePixelRatio)+' '+navigator.userAgent)}
        onload=size; onresize=size;
        f.onclick=e=>report('click '+e.isTrusted); f.oninput=()=>report('text '+f.value);
        </script>"#;

    // The parent drives each step with a real click. A frame POST must keep its
    // target, method and encoded body through the native decision.
    const POLICY: &str = r#"<!doctype html><style>button{position:fixed;inset:0}iframe{display:none}</style>
        <iframe name=slot></iframe><button>Continue</button>
        <form target=slot method=post><input name=token value="a b&amp;c"></form>
        <script>
        let step=0, lengthBeforeDeny;
        const form=document.forms[0];
        onload=()=>{document.title='policy ready'};
        document.querySelector('button').onclick=()=>{
          switch(++step){
          case 1: form.action='/allowed';form.submit();break;
          case 2: lengthBeforeDeny=history.length;form.action='/denied';form.submit();break;
          case 3: document.title='frame after deny '+frames.slot.location.pathname+' '+
              frames.slot.marker+' '+(history.length===lengthBeforeDeny);break;
          case 4: alert('notice');
              const yes=confirm('accept?'), no=confirm('decline?');
              const value=prompt('edit?','seed'), cancelled=prompt('cancel?','seed');
              document.title='dialogs '+[yes,no,value,cancelled===null].join(' ');break;
          case 5: location.href=URL.createObjectURL(new Blob(['<title>blob landed</title>'],{type:'text/html'}));break;
          }
        };
        </script>"#;

    const CLOSING: &str = r#"<!doctype html><style>button{position:fixed;inset:0}iframe{display:none}</style>
        <iframe name=slot></iframe><form action=/retired method=post target=slot></form>
        <button onclick="window.close()">Close</button>
        <script>onload=()=>document.forms[0].submit()</script>"#;

    const COMPOSED: &str = r#"<!doctype html><style>
        body{margin:0;width:2000px;height:2000px}
        button{position:fixed;top:0;bottom:0;width:50%;cursor:pointer}
        #left{left:0}#right{right:0}</style>
        <button id=left></button><button id=right></button>
        <script>
        const clicks=[];
        // Wait for the new layout to paint before the host sends mouse input.
        onload=onresize=()=>requestAnimationFrame(()=>requestAnimationFrame(()=>{
          document.title=location.pathname+' '+Math.round(innerWidth*devicePixelRatio);
        }));
        onclick=e=>{clicks.push(e.target.id);document.title=location.pathname+' '+clicks.join(',')};
        onscroll=()=>document.title=location.pathname+' scroll '+(scrollY>0)+' '+(scrollX>0);
        </script>"#;

    struct Request {
        method: String,
        path: String,
        user_agent: String,
        body: Vec<u8>,
        marker: bool,
    }

    type Requests = Arc<Mutex<Vec<Request>>>;

    fn respond(mut stream: TcpStream, requests: Requests) -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let mut parts = line.split_whitespace();
        let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
            return Ok(());
        };
        let (method, path) = (method.to_owned(), path.to_owned());
        let mut length = 0;
        let mut marker = false;
        let mut user_agent = String::new();
        let mut cookie = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 || line.trim_end().is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().map_err(std::io::Error::other)?;
                }
                marker |= name.eq_ignore_ascii_case("X-ExplorerKit-App-Navigation");
                if name.eq_ignore_ascii_case("Cookie") {
                    cookie = value.trim().to_owned();
                }
                if name.eq_ignore_ascii_case("User-Agent") {
                    user_agent = value.trim().to_owned();
                }
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        if let Some(action) = path.strip_prefix("/store/") {
            let mut header = String::new();
            let mut script = String::new();
            if matches!(action, "default" | "A" | "B") {
                header = format!("Set-Cookie: sid={action}; Path=/; Max-Age=3600; HttpOnly\r\n");
                script = format!(
                    "localStorage.setItem('sid','{action}');
                    await new Promise((resolve,reject)=>{{
                        const r=indexedDB.open('account');
                        r.onsuccess=()=>{{r.result.close();resolve()}};
                        r.onerror=reject;
                    }})"
                );
            }
            let sent = match cookie.as_str() {
                "" => "empty",
                "sid=default" => "default",
                "sid=A" => "A",
                "sid=B" => "B",
                _ => "unexpected",
            };
            return write!(stream, "HTTP/1.1 200 OK\r\n{header}Content-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n<script>
                (async()=>{{
                const db = (await indexedDB.databases()).some(db=>db.name==='account');
                const prior = localStorage.getItem('sid') || 'empty';
                {script};
                document.title = '{action}:{sent}:' + prior + ':' + db + ':' + document.cookie;
                }})();
            </script>");
        }
        let html = match path.as_str() {
            "/one" | "/two" => COMPOSED,
            "/policy" => POLICY,
            "/allowed" => {
                "<script>window.marker='live';parent.document.title='frame allowed'</script>"
            }
            "/closing" => CLOSING,
            "/unanswered" => "<script>onload=()=>confirm('unfinished')</script>",
            _ => HTML,
        };
        let stall = path == "/stall";
        requests.lock().unwrap().push(Request {
            method,
            path,
            user_agent,
            body,
            marker,
        });
        if stall {
            stream.set_read_timeout(Some(Duration::from_secs(45)))?;
            return stream.read(&mut [0]).map(|_| ());
        }
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len())
    }

    fn serve_page() -> std::io::Result<(String, Requests)> {
        let server = TcpListener::bind(("127.0.0.1", 0))?;
        let url = format!("http://{}", server.local_addr()?);
        let requests = Requests::default();
        let log = Arc::clone(&requests);
        thread::spawn(move || {
            for stream in server.incoming().flatten() {
                // Chromium may open a second, speculative connection before sending a request.
                let log = Arc::clone(&log);
                thread::spawn(move || respond(stream, log));
            }
        });
        Ok((url, requests))
    }

    fn viewport(x: i32, y: i32, width: u32, height: u32) -> SurfaceViewport {
        SurfaceViewport::with_origin(
            SurfacePoint::new(x, y),
            SurfaceSize::new(width, height),
            1.0,
        )
    }

    fn pump_messages() {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn pump(
        sdk: &mut Runtime<WindowsWebView2Host>,
        view: WebViewHandle,
        events: &mut Vec<HostEvent>,
    ) -> Result<(), Box<dyn Error>> {
        pump_messages();
        sdk.perform_all_updates()?;
        for event in sdk.drain_events() {
            assert_eq!(event.webview, view, "event from retired view");
            println!("{view:?} {:?}", event.event);
            events.push(event.event);
        }
        Ok(())
    }

    fn wait_event(
        sdk: &mut Runtime<WindowsWebView2Host>,
        view: WebViewHandle,
        events: &mut Vec<HostEvent>,
        expected: &str,
        matches: impl Fn(&HostEvent) -> bool,
    ) -> Result<HostEvent, Box<dyn Error>> {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(index) = events.iter().position(&matches) {
                return Ok(events.remove(index));
            }
            if Instant::now() >= until {
                return Err(
                    format!("timed out waiting for {expected}; observed {events:?}").into(),
                );
            }
            pump(sdk, view, events)?;
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_title(
        sdk: &mut Runtime<WindowsWebView2Host>,
        view: WebViewHandle,
        events: &mut Vec<HostEvent>,
        expected: &str,
    ) -> Result<(), Box<dyn Error>> {
        wait_event(
            sdk,
            view,
            events,
            expected,
            |event| matches!(event, HostEvent::PageTitleChanged {title: Some(title)} if title == expected),
        )?;
        Ok(())
    }

    fn renderer(parent: HWND) -> Result<HWND, Box<dyn Error>> {
        /// # Safety
        /// `data` must point to a uniquely borrowed, live `Vec<HWND>` throughout enumeration.
        unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
            let mut name = [0; 128];
            let len = unsafe { GetClassNameW(hwnd, &mut name) };
            if name[..len as usize]
                .iter()
                .copied()
                .eq("Chrome_RenderWidgetHostHWND".encode_utf16())
            {
                unsafe {
                    (&mut *(data.0 as *mut Vec<HWND>)).push(hwnd);
                }
            }
            BOOL(1)
        }
        let mut found = Vec::<HWND>::new();
        // Enumeration is synchronous and the callback borrows this vector only during the call.
        let _ = unsafe {
            EnumChildWindows(
                Some(parent),
                Some(visit),
                LPARAM((&mut found as *mut Vec<HWND>) as isize),
            )
        };
        match found.as_slice() {
            [hwnd] => Ok(*hwnd),
            _ => Err(format!("expected one attached renderer, found {}", found.len()).into()),
        }
    }

    fn check_bounds(parent: HWND, viewport: SurfaceViewport) -> windows::core::Result<()> {
        let mut outer = RECT::default();
        let mut slot = RECT::default();
        unsafe {
            // The fixture's borderless parent has its client origin at its window origin.
            GetWindowRect(parent, &mut outer)?;
            GetWindowRect(GetWindow(parent, GW_CHILD)?, &mut slot)?;
        }
        let x = slot.left - outer.left;
        let y = slot.top - outer.top;
        assert_eq!((x, y), (viewport.origin.x, viewport.origin.y));
        assert_eq!(slot.right - slot.left, viewport.size.width as i32);
        assert_eq!(slot.bottom - slot.top, viewport.size.height as i32);
        println!(
            "Native child at parent-relative ({x}, {y}) with size {:?}",
            viewport.size
        );
        Ok(())
    }

    fn click(child: HWND) -> windows::core::Result<()> {
        let point = LPARAM((20 << 16) | 20);
        unsafe {
            PostMessageW(Some(child), WM_MOUSEMOVE, WPARAM(0), point)?;
            PostMessageW(Some(child), WM_LBUTTONDOWN, WPARAM(1), point)?;
            PostMessageW(Some(child), WM_LBUTTONUP, WPARAM(0), point)?;
        }
        Ok(())
    }

    fn navigation(
        sdk: &mut Runtime<WindowsWebView2Host>,
        view: WebViewHandle,
        events: &mut Vec<HostEvent>,
        expected: &str,
    ) -> Result<String, Box<dyn Error>> {
        match wait_event(sdk, view, events, expected, |event| {
            matches!(event, HostEvent::NavigationRequested { .. })
        })? {
            HostEvent::NavigationRequested { navigation_id, url } => {
                assert_eq!(url, expected);
                Ok(navigation_id)
            }
            _ => unreachable!(),
        }
    }

    fn check_navigation(
        sdk: &mut Runtime<WindowsWebView2Host>,
        session: SessionHandle,
        url: &str,
        requests: &Requests,
    ) -> Result<(), Box<dyn Error>> {
        let view = sdk.create_webview(session)?;
        sdk.attach_surface_with_viewport(view, HostSurface::new("page"), viewport(0, 0, 480, 320))?;
        let a = format!("{url}/a");
        let b = format!("{url}/b");
        let loaded = |sdk: &mut Runtime<WindowsWebView2Host>,
                      target: &str|
         -> Result<Vec<HostEvent>, Box<dyn Error>> {
            let mut events = Vec::new();
            while let HostEvent::NavigationRequested { navigation_id, url } =
                wait_event(sdk, view, &mut events, target, |event| {
                    matches!(
                        event,
                        HostEvent::NavigationRequested { .. }
                            | HostEvent::LoadStatusChanged {
                                status: LoadStatusKind::Complete
                            }
                    )
                })?
            {
                assert_eq!(url, target);
                sdk.resolve_navigation_request(view, &navigation_id, true)?;
            }
            Ok(events)
        };
        let history = |sdk: &mut Runtime<WindowsWebView2Host>,
                       target: &str,
                       can_go_back,
                       can_go_forward|
         -> Result<(), Box<dyn Error>> {
            let events = loaded(sdk, target)?;
            assert!(
                events.contains(&HostEvent::HistoryChanged {
                    entries: vec![target.to_owned()],
                    current: 0,
                    can_go_back,
                    can_go_forward,
                }),
                "{events:?}"
            );
            assert!(
                events.contains(&HostEvent::NavigationStateChanged {
                    can_go_back,
                    can_go_forward,
                }),
                "{events:?}"
            );
            Ok(())
        };
        sdk.load_url(view, &a)?;
        history(sdk, &a, false, false)?;
        sdk.load_url(view, &b)?;
        history(sdk, &b, true, false)?;
        sdk.go_back(view)?;
        history(sdk, &a, false, true)?;
        sdk.go_forward(view)?;
        history(sdk, &b, true, false)?;

        let b_requests = || {
            requests
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.path == "/b")
                .count()
        };
        let before = b_requests();
        sdk.reload(view)?;
        loaded(sdk, &b)?;
        assert_eq!(b_requests(), before + 1);
        println!(
            "{view:?} first Reload increased /b requests from {before} to {}",
            b_requests()
        );

        let mut events = Vec::new();
        sdk.load_url(view, format!("{url}/stall"))?;
        let until = Instant::now() + Duration::from_secs(15);
        while !requests.lock().unwrap().iter().any(|r| r.path == "/stall") {
            assert!(Instant::now() < until, "server never received /stall");
            pump(sdk, view, &mut events)?;
            thread::sleep(Duration::from_millis(5));
        }
        assert!(sdk.system_webview_is_loading(view)?);
        sdk.stop_loading(view)?;
        wait_event(sdk, view, &mut events, "stop", |event| {
            matches!(
                event,
                HostEvent::LoadStatusChanged {
                    status: LoadStatusKind::Complete
                }
            )
        })?;
        assert!(!sdk.system_webview_is_loading(view)?);
        println!("{view:?} Stop ended loading with /stall unanswered");
        let error = sdk.blur(view).unwrap_err();
        assert!(error.to_string().contains("move focus"), "{error}");
        println!("{view:?} Blur rejected: {error}");
        sdk.destroy_webview(view)?;
        Ok(())
    }

    fn check_policy(
        sdk: &mut Runtime<WindowsWebView2Host>,
        session: SessionHandle,
        parent: HWND,
        url: &str,
        requests: &Requests,
    ) -> Result<(), Box<dyn Error>> {
        let initial = viewport(12, 20, 480, 320);
        let view = sdk.create_webview(session)?;
        let mut events = Vec::new();
        // This path also exercises an explicit app URL queued before attach.
        sdk.load_url(view, format!("{url}/policy"))?;
        sdk.attach_surface_with_viewport(view, HostSurface::new("page"), initial)?;
        wait_title(sdk, view, &mut events, "policy ready")?;
        let child = renderer(parent)?;
        click(child)?;
        let allow = navigation(sdk, view, &mut events, &format!("{url}/allowed"))?;
        assert!(!requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.path == "/allowed"));
        sdk.resolve_navigation_request(view, &allow, true)?;
        wait_title(sdk, view, &mut events, "frame allowed")?;
        assert!(sdk.resolve_navigation_request(view, &allow, false).is_err());
        click(child)?;
        let deny = navigation(sdk, view, &mut events, &format!("{url}/denied"))?;
        sdk.resolve_navigation_request(view, &deny, false)?;
        click(child)?;
        wait_title(
            sdk,
            view,
            &mut events,
            "frame after deny /allowed live true",
        )?;

        click(child)?;
        for (kind, message, confirmed, value) in [
            (SimpleDialogKind::Alert, "notice", true, None),
            (SimpleDialogKind::Confirm, "accept?", true, None),
            (SimpleDialogKind::Confirm, "decline?", false, None),
            (SimpleDialogKind::Prompt, "edit?", true, Some("replacement")),
            (SimpleDialogKind::Prompt, "cancel?", false, None),
        ] {
            let event = wait_event(sdk, view, &mut events, message, |e| {
                matches!(e, HostEvent::SimpleDialogRequested { .. })
            })?;
            let HostEvent::SimpleDialogRequested {
                dialog_id,
                kind: actual_kind,
                message: actual_message,
                default_value,
            } = event
            else {
                unreachable!()
            };
            assert_eq!(actual_kind, kind);
            assert_eq!(actual_message, message);
            assert_eq!(
                default_value.as_deref(),
                (kind == SimpleDialogKind::Prompt).then_some("seed")
            );
            sdk.resolve_simple_dialog(view, &dialog_id, confirmed, value)?;
            assert!(sdk
                .resolve_simple_dialog(view, &dialog_id, confirmed, value)
                .is_err());
        }
        wait_title(
            sdk,
            view,
            &mut events,
            "dialogs true false replacement true",
        )?;
        // Discard prior load observations before the page navigates to its blob.
        events.retain(|e| !matches!(e, HostEvent::LoadStatusChanged { .. }));
        click(child)?;
        wait_event(
            sdk,
            view,
            &mut events,
            "blob URL",
            |e| matches!(e, HostEvent::UrlChanged {url} if url.starts_with("blob:")),
        )?;
        for expected in [LoadStatusKind::Started, LoadStatusKind::Complete] {
            wait_event(
                sdk,
                view,
                &mut events,
                "blob load status",
                |e| matches!(e, HostEvent::LoadStatusChanged {status} if *status==expected),
            )?;
        }
        wait_title(sdk, view, &mut events, "blob landed")?;
        assert!(!events
            .iter()
            .any(|e| matches!(e, HostEvent::NavigationRequested { .. })));
        sdk.load_url(view, format!("{url}/unanswered"))?;
        let dialog = wait_event(
            sdk,
            view,
            &mut events,
            "unanswered confirm",
            |e| matches!(e, HostEvent::SimpleDialogRequested {kind: SimpleDialogKind::Confirm, message, ..} if message == "unfinished"),
        )?;
        let HostEvent::SimpleDialogRequested { dialog_id, .. } = dialog else {
            unreachable!()
        };
        sdk.destroy_webview(view)?;
        events.clear();
        pump(sdk, view, &mut events)?;
        assert_eq!(
            events,
            [HostEvent::SimpleDialogDismissed {
                dialog_id: dialog_id.clone()
            }]
        );
        assert!(sdk
            .resolve_simple_dialog(view, &dialog_id, true, None)
            .is_err());

        let closing = sdk.create_webview(session)?;
        events.clear();
        sdk.attach_surface_with_viewport(closing, HostSurface::new("page"), initial)?;
        sdk.load_url(closing, format!("{url}/closing"))?;
        let retired = navigation(sdk, closing, &mut events, &format!("{url}/retired"))?;
        click(renderer(parent)?)?;
        wait_event(sdk, closing, &mut events, "native close", |e| {
            matches!(e, HostEvent::Closed)
        })?;
        pump(sdk, closing, &mut events)?;
        assert!(!events.contains(&HostEvent::Closed));
        assert!(sdk
            .resolve_navigation_request(closing, retired, true)
            .is_err());
        assert!(sdk.load_url(closing, url).is_err());
        assert!(unsafe { GetWindow(parent, GW_CHILD) }.is_err());
        let wire = requests.lock().unwrap();
        let allowed: Vec<_> = wire.iter().filter(|r| r.path == "/allowed").collect();
        assert_eq!(allowed.len(), 1);
        assert_eq!(allowed[0].method, "POST");
        assert_eq!(allowed[0].body, b"token=a+b%26c");
        assert!(!wire
            .iter()
            .any(|r| r.path == "/denied" || r.path == "/retired" || r.marker));
        println!("Loopback received the allowed frame POST once with token=a+b%26c, no denied or retired POSTs, and no app navigation marker");
        Ok(())
    }

    fn check_stores(
        folder: &std::path::Path,
        sdk: &mut Runtime<WindowsWebView2Host>,
        session: SessionHandle,
        url: &str,
    ) -> Result<(), Box<dyn Error>> {
        use explorerkit::{
            site_data::{SiteDataErrorKind as Kind, WebsiteStoreId},
            ExplorerKitError,
        };
        let guid = unsafe { windows::Win32::System::Com::CoCreateGuid() }?.to_u128();
        let a = WebsiteStoreId::try_from(guid.to_be_bytes())?;
        let mut bytes = a.into_bytes();
        bytes[15] ^= 1;
        let b = WebsiteStoreId::try_from(bytes)?;
        let other = sdk.create_session();
        let visit = |sdk: &mut Runtime<WindowsWebView2Host>,
                     view,
                     action: &str,
                     prior: &str,
                     attach|
         -> Result<(), Box<dyn Error>> {
            sdk.load_url(view, format!("{url}/store/{action}"))?;
            if attach {
                sdk.attach_surface_with_viewport(
                    view,
                    HostSurface::new("page"),
                    viewport(0, 0, 240, 160),
                )?;
            }
            let expected = format!("{action}:{prior}:{prior}:{}:", prior != "empty");
            let until = Instant::now() + Duration::from_secs(15);
            loop {
                pump_messages();
                sdk.perform_all_updates()?;
                for e in sdk.drain_events() {
                    if e.webview == view
                        && matches!(e.event, HostEvent::PageTitleChanged { title: Some(ref t) } if t == &expected)
                    {
                        println!("store HTTP, localStorage and IndexedDB {expected}");
                        return Ok(());
                    }
                }
                assert!(Instant::now() < until, "missing {expected}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let first = sdk.webview(session).website_store(a).create()?;
        // Environment variables and enterprise policy can override the requested folder.
        let guard = folder.join(format!("ek{guid:032x}.lock"));
        assert!(guard.is_file(), "WebView2 redirected the test data folder");
        let clear_and_wait = |sdk: &mut Runtime<WindowsWebView2Host>,
                              id: WebsiteStoreId|
         -> Result<(), Box<dyn Error>> {
            let mut clear = sdk.clear_website_data(id)?;
            assert!(clear.try_take().is_none());
            assert!(matches!(
                sdk.webview(session).website_store(id).create(),
                Err(ExplorerKitError::Host(e)) if e.site_data_error_kind() == Some(Kind::Busy)
            ));
            assert_eq!(sdk.clear_website_data(id).err().unwrap().kind, Kind::Busy);
            let until = Instant::now() + Duration::from_secs(15);
            loop {
                pump_messages();
                sdk.perform_all_updates()?;
                if let Some(result) = clear.try_take() {
                    result?;
                    break;
                }
                assert!(Instant::now() < until, "native clear did not finish");
                thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        };
        // A fresh store and a repeat clear both require native completion.
        clear_and_wait(sdk, b)?;
        clear_and_wait(sdk, b)?;
        println!("Fresh and repeat native clears completed");
        let blocked = guid ^ 2;
        std::fs::create_dir(folder.join(format!("ek{blocked:032x}.lock")))?;
        let inaccessible = WebsiteStoreId::try_from(blocked.to_be_bytes())?;
        assert_eq!(
            sdk.clear_website_data(inaccessible).err().unwrap().kind,
            Kind::NotReady
        );
        assert!(matches!(
            sdk.webview(session).website_store(inaccessible).create(),
            Err(ExplorerKitError::Host(e)) if e.site_data_error_kind() == Some(Kind::NotReady)
        ));
        let default = sdk.webview(session).create()?;
        visit(sdk, default, "default", "empty", true)?;
        assert_eq!(sdk.clear_website_data(a).err().unwrap().kind, Kind::Busy);
        visit(sdk, first, "A", "empty", true)?;
        let second = sdk.webview(other).website_store(a).create()?;
        visit(sdk, second, "shared", "A", true)?;
        let sibling = sdk.webview(session).website_store(b).create()?;
        visit(sdk, sibling, "B", "empty", true)?;
        sdk.destroy_webview(first)?;
        assert_eq!(sdk.clear_website_data(a).err().unwrap().kind, Kind::Busy);
        visit(sdk, second, "survivor", "A", false)?;
        sdk.destroy_webview(second)?;
        clear_and_wait(sdk, a)?;
        let reopened = sdk.webview(session).website_store(a).create()?;
        visit(sdk, reopened, "cleared", "empty", true)?;
        visit(sdk, sibling, "unaffected", "B", false)?;
        visit(sdk, default, "preserved", "default", false)?;
        for view in [default, sibling, reopened] {
            sdk.destroy_webview(view)?;
        }
        // A partial marker is a pre-dispatch failure. Ordinary browsing can recover.
        std::fs::write(&guard, [1, 2])?;
        let retry = sdk.webview(session).website_store(a).create()?;
        sdk.destroy_webview(retry)?;
        assert_eq!(guard.metadata()?.len(), 0);
        drop(sdk.clear_website_data(a)?);
        assert_eq!(sdk.clear_website_data(a).err().unwrap().kind, Kind::Busy);
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            pump_messages();
            sdk.perform_all_updates()?;
            match sdk.webview(session).website_store(a).create() {
                Ok(view) => {
                    sdk.destroy_webview(view)?;
                    break;
                }
                Err(ExplorerKitError::Host(e)) if e.site_data_error_kind() == Some(Kind::Busy) => {}
                Err(e) => return Err(e.into()),
            }
            assert!(Instant::now() < until, "dropped clear still pending");
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    fn check_composition(parent: HWND, folder: &std::path::Path) -> Result<(), Box<dyn Error>> {
        use windows::Win32::Graphics::DirectComposition::{
            DCompositionCreateDevice2, IDCompositionDesktopDevice,
        };

        let (url, requests) = serve_page()?;
        let raw = NonZeroIsize::new(parent.0 as isize);
        let host = WindowsWebView2Host::new(move |_| raw, folder.to_owned())?.with_composition();
        let mut sdk = Runtime::new(host);
        let session = sdk.create_session();
        let one = sdk.create_webview(session)?;
        let initial = viewport(80, 40, 320, 240);
        let device: IDCompositionDesktopDevice = unsafe { DCompositionCreateDevice2(None)? };
        let occupied = unsafe { device.CreateTargetForHwnd(parent, false)? };
        let error = sdk
            .attach_surface_with_viewport(one, HostSurface::new("one"), initial)
            .unwrap_err();
        assert!(
            error.to_string().contains("lower composition target"),
            "{error}"
        );
        drop(occupied);
        let leave = HostInputEvent::Pointer(PointerInputEvent::LeftViewport);
        assert!(sdk.dispatch_input_event(one, leave.clone()).is_err());
        sdk.load_url(one, format!("{url}/one"))?;
        sdk.attach_surface_with_viewport(one, HostSurface::new("one"), initial)?;
        wait_title(&mut sdk, one, &mut Vec::new(), "/one 320")?;
        assert!(sdk.detach_surface(one).is_err());
        let click =
            |sdk: &mut Runtime<WindowsWebView2Host>, view, x| -> Result<(), Box<dyn Error>> {
                sdk.dispatch_input_event(
                    view,
                    HostInputEvent::Pointer(PointerInputEvent::moved(x, 60.)),
                )?;
                for action in [PointerButtonAction::Pressed, PointerButtonAction::Released] {
                    sdk.dispatch_input_event(
                        view,
                        HostInputEvent::Pointer(PointerInputEvent::button(
                            action,
                            PointerButton::Primary,
                            x,
                            60.,
                        )),
                    )?;
                }
                Ok(())
            };
        let mut events = Vec::new();
        click(&mut sdk, one, 190.)?;
        wait_title(&mut sdk, one, &mut events, "/one right")?;
        sdk.dispatch_input_event(
            one,
            HostInputEvent::Pointer(PointerInputEvent::moved(200., 60.)),
        )?;
        wait_event(
            &mut sdk,
            one,
            &mut events,
            "hand cursor",
            |e| matches!(e, HostEvent::CursorChanged { cursor } if cursor == "pointer"),
        )?;
        sdk.dispatch_input_event(one, leave.clone())?;

        // A second page shares the same lower target but receives its own mouse stream.
        let guid = unsafe { windows::Win32::System::Com::CoCreateGuid() }?.to_u128();
        let store = explorerkit::site_data::WebsiteStoreId::try_from(guid.to_be_bytes())?;
        let two = sdk.webview(session).website_store(store).create()?;
        sdk.attach_surface_with_viewport(
            two,
            HostSurface::new("two"),
            viewport(430, 40, 320, 240),
        )?;
        sdk.load_url(two, format!("{url}/two"))?;
        let wait_two = |sdk: &mut Runtime<WindowsWebView2Host>,
                        expected: &str|
         -> Result<(), Box<dyn Error>> {
            let until = Instant::now() + Duration::from_secs(15);
            loop {
                pump_messages();
                sdk.perform_all_updates()?;
                for event in sdk.drain_events() {
                    assert!(event.webview == one || event.webview == two);
                    println!("{:?} {:?}", event.webview, event.event);
                    if let HostEvent::PageTitleChanged { title: Some(title) } = event.event {
                        assert_eq!(
                            event.webview, two,
                            "unexpected title on first page: {title}"
                        );
                        if title == expected {
                            return Ok(());
                        }
                    }
                }
                assert!(Instant::now() < until, "missing {expected}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        wait_two(&mut sdk, "/two 320")?;
        click(&mut sdk, two, 70.)?;
        wait_two(&mut sdk, "/two left")?;
        sdk.destroy_webview(two)?;
        assert!(sdk.dispatch_input_event(two, leave).is_err());

        sdk.update_surface_viewport(one, viewport(125, 100, 480, 300))?;
        wait_title(&mut sdk, one, &mut Vec::new(), "/one 480")?;
        click(&mut sdk, one, 190.)?;
        wait_title(&mut sdk, one, &mut Vec::new(), "/one right,left")?;
        for (x, y, mode, expected) in [
            (0., -1., PointerScrollMode::Lines, "/one scroll true false"),
            (
                -100.,
                0.,
                PointerScrollMode::Pixels,
                "/one scroll true true",
            ),
        ] {
            sdk.dispatch_input_event(
                one,
                HostInputEvent::Pointer(PointerInputEvent::wheel(x, y, mode, 70., 60.)),
            )?;
            wait_title(&mut sdk, one, &mut Vec::new(), expected)?;
        }
        sdk.destroy_webview(one)?;
        // The app can claim the lower target again while the host is still alive.
        drop(unsafe { device.CreateTargetForHwnd(parent, false)? });
        check_navigation(&mut sdk, session, &url, &requests)?;
        sdk.shutdown()?;
        drop(unsafe { device.CreateTargetForHwnd(parent, false)? });
        println!("Composition routing, scrolling, navigation and target release passed");
        Ok(())
    }

    pub(super) fn run() -> Result<(), Box<dyn Error>> {
        assert!(
            std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_none(),
            "test requires a private WebView2 folder"
        );
        let bootstrapper =
            std::env::current_exe()?.with_file_name("MicrosoftEdgeWebview2Setup.exe");
        thread::spawn(move || {
            explorerkit::webview::windows::ensure_webview2_runtime(&bootstrapper)
        })
        .join()
        .expect("WebView2 setup thread panicked")?;
        // A second call must succeed even when the bootstrapper is unavailable.
        explorerkit::webview::windows::ensure_webview2_runtime(std::path::Path::new(""))?;
        assert!(explorerkit::webview::windows::is_webview2_runtime_installed()?);
        let (url, requests) = serve_page()?;
        let folder = std::env::temp_dir().join(format!(
            "explorerkit-webview2-test-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&folder)?;
        println!("WebView2 fixture store {}", folder.display());
        let parent = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("ExplorerKit ordinary page"),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                800,
                600,
                None,
                None,
                None,
                None,
            )?
        };
        let raw = NonZeroIsize::new(parent.0 as isize).unwrap();
        let resolve = move |s: &HostSurface| (s.id() == "page").then_some(raw);
        let initial = viewport(12, 20, 480, 320);
        let resized = viewport(32, 44, 240, 160);
        let invalid = folder.with_extension("ordinary-file");
        let sibling = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("app-owned sibling"),
                WS_CHILD,
                0,
                0,
                1,
                1,
                Some(parent),
                None,
                None,
                None,
            )?
        };
        std::fs::File::create_new(&invalid)?;
        let mut failed = Runtime::new(WindowsWebView2Host::new(resolve, invalid.clone())?);
        let session = failed.create_session();
        let view = failed.create_webview(session)?;
        for attempt in 1..=2 {
            let error = failed
                .attach_surface_with_viewport(view, HostSurface::new("page"), initial)
                .expect_err("invalid profile path must reject attach");
            assert_eq!(unsafe { GetWindow(parent, GW_CHILD)? }, sibling);
            assert!(
                unsafe { GetWindow(sibling, GW_HWNDNEXT) }.is_err(),
                "failed attach leaked a sibling"
            );
            println!(
                "Attach attempt {attempt} failed ({error}); only the app-owned sibling remains"
            );
        }
        failed.shutdown()?;
        unsafe {
            DestroyWindow(sibling)?;
        }
        std::fs::remove_file(invalid)?;
        // canonicalize returns a verbatim path. A trailing dot would select a
        // different Win32 directory if the host simply stripped the prefix.
        let canonical = folder.canonicalize()?;
        let ambiguous = canonical.join("profile.");
        let mut failed = Runtime::new(WindowsWebView2Host::new(resolve, ambiguous.clone())?);
        let session = failed.create_session();
        let view = failed.create_webview(session)?;
        failed
            .attach_surface_with_viewport(view, HostSurface::new("page"), initial)
            .expect_err("ambiguous user-data folder must reject attach");
        failed.shutdown()?;
        assert!(!ambiguous.exists() && !folder.join("profile").exists());
        let mut sdk = Runtime::new(
            WindowsWebView2Host::new(resolve, canonical)?
                .with_system_user_agent(UserAgent::custom("Example/1").append("Reader/2")),
        );
        let session = sdk.create_session();
        let mut previous = None;
        for name in ["first", "reopened"] {
            let mut events = Vec::new();
            let view = sdk.create_webview(session)?;
            assert_ne!(Some(view), previous);
            // The previous attachment warmed the environment. Interrupt only the new
            // controller, then let the same view retry while COM completions are pumped.
            if previous.is_some() {
                const QUIT_CODE: i32 = 37;
                unsafe { PostQuitMessage(QUIT_CODE) };
                let error = sdk
                    .attach_surface_with_viewport(view, HostSurface::new("page"), initial)
                    .expect_err("WM_QUIT must interrupt controller creation");
                assert!(error.to_string().contains("WM_QUIT"), "{error}");
                let mut quit = MSG::default();
                // PostQuitMessage synthesizes WM_QUIT after higher-priority queued work.
                let until = Instant::now() + Duration::from_secs(3);
                loop {
                    if unsafe { PeekMessageW(&mut quit, None, 0, 0, PM_REMOVE) }.as_bool() {
                        if quit.message == WM_QUIT {
                            break;
                        }
                        unsafe {
                            let _ = TranslateMessage(&quit);
                            DispatchMessageW(&quit);
                        }
                    } else {
                        thread::sleep(Duration::from_millis(2));
                    }
                    assert!(
                        Instant::now() < until,
                        "interrupted attach swallowed WM_QUIT"
                    );
                }
                assert_eq!((quit.message, quit.wParam.0), (WM_QUIT, QUIT_CODE as usize));
                assert!(unsafe { GetWindow(parent, GW_CHILD) }.is_err());
                println!("Controller attach interrupted; parent has no mount, outer loop received WM_QUIT({QUIT_CODE})");
            }
            sdk.attach_surface_with_viewport(view, HostSurface::new("page"), initial)?;
            sdk.load_url(view, format!("{url}/{name}"))?;
            wait_title(
                &mut sdk,
                view,
                &mut events,
                &format!("/{name} 480x320 Example/1 Reader/2"),
            )?;
            let path = format!("/{name}");
            let wire = requests.lock().unwrap();
            let first = wire.iter().find(|request| request.path == path).unwrap();
            assert_eq!(first.user_agent, "Example/1 Reader/2");
            drop(wire);
            check_bounds(parent, initial)?;
            assert!(sdk
                .dispatch_input_event(
                    view,
                    HostInputEvent::Pointer(PointerInputEvent::LeftViewport)
                )
                .is_err());
            sdk.update_surface_viewport(view, resized)?;
            wait_title(
                &mut sdk,
                view,
                &mut events,
                &format!("/{name} 240x160 Example/1 Reader/2"),
            )?;
            check_bounds(parent, resized)?;
            let child = renderer(parent)?;
            click(child)?;
            wait_title(&mut sdk, view, &mut events, &format!("/{name} click true"))?;
            unsafe {
                PostMessageW(Some(child), WM_CHAR, WPARAM(b'K' as usize), LPARAM(1))?;
            }
            wait_title(&mut sdk, view, &mut events, &format!("/{name} text K"))?;
            sdk.destroy_webview(view)?;
            assert!(
                unsafe { GetWindow(parent, GW_CHILD) }.is_err(),
                "SDK child survived destroy"
            );
            assert!(
                sdk.load_url(view, &url).is_err(),
                "retired handle accepted a command"
            );
            println!("{view:?} destroyed while attached; application parent has no child");
            previous = Some(view);
        }
        check_navigation(&mut sdk, session, &url, &requests)?;
        check_policy(&mut sdk, session, parent, &url, &requests)?;
        check_stores(&folder, &mut sdk, session, &url)?;
        sdk.shutdown()?;
        check_composition(parent, &folder.join("composition"))?;
        unsafe {
            DestroyWindow(parent)?;
        }
        println!("Runtime shutdown returned and application parent closed");
        Ok(())
    }
}
