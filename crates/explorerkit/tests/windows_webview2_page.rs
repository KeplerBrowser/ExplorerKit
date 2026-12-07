#[cfg(not(target_os = "windows"))]
fn main() {}

#[cfg(target_os = "windows")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    page::run()
}

#[cfg(target_os = "windows")]
mod page {
    use std::{
        error::Error,
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        num::NonZeroIsize,
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use explorerkit::{
        webview::windows::WindowsWebView2Host, HostEvent, HostSurface, Runtime, SurfacePoint,
        SurfaceSize, SurfaceViewport, WebViewHandle,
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
        function size(){report(Math.round(innerWidth*devicePixelRatio)+'x'+Math.round(innerHeight*devicePixelRatio))}
        onload=size; onresize=size;
        f.onclick=e=>report('click '+e.isTrusted); f.oninput=()=>report('text '+f.value);
        </script>"#;

    fn serve_page() -> std::io::Result<String> {
        let server = TcpListener::bind(("127.0.0.1", 0))?;
        let url = format!("http://{}", server.local_addr()?);
        thread::spawn(move || {
            for mut stream in server.incoming().flatten() {
                // Chromium may open a second, speculative connection before sending a request.
                thread::spawn(move || -> std::io::Result<()> {
                    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
                    for line in BufReader::new(&stream).lines() {
                        if line?.is_empty() {
                            break;
                        }
                    }
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{HTML}", HTML.len())
                });
            }
        });
        Ok(url)
    }

    fn viewport(x: i32, y: i32, width: u32, height: u32) -> SurfaceViewport {
        SurfaceViewport::with_origin(
            SurfacePoint::new(x, y),
            SurfaceSize::new(width, height),
            1.0,
        )
    }

    fn wait_title(
        sdk: &mut Runtime<WindowsWebView2Host>,
        view: WebViewHandle,
        expected: &str,
    ) -> Result<(), Box<dyn Error>> {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            sdk.perform_all_updates()?;
            for event in sdk.drain_events() {
                assert_eq!(event.webview, view, "event from retired view");
                if let HostEvent::PageTitleChanged { title: Some(title) } = event.event {
                    println!("{view:?} DOM {title}");
                    if title == expected {
                        return Ok(());
                    }
                }
            }
            if Instant::now() >= until {
                return Err(format!("timed out waiting for {expected}").into());
            }
            thread::sleep(Duration::from_millis(5));
        }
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

    pub(super) fn run() -> Result<(), Box<dyn Error>> {
        let url = serve_page()?;
        let folder = std::env::temp_dir().join(format!(
            "explorerkit-webview2-test-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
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
        let mut sdk = Runtime::new(WindowsWebView2Host::new(resolve, folder)?);
        let session = sdk.create_session();
        let mut previous = None;
        for name in ["first", "reopened"] {
            let view = sdk.create_webview(session)?;
            assert_ne!(Some(view), previous);
            sdk.attach_surface_with_viewport(view, HostSurface::new("page"), initial)?;
            sdk.load_url(view, format!("{url}/{name}"))?;
            wait_title(&mut sdk, view, &format!("/{name} 480x320"))?;
            check_bounds(parent, initial)?;
            sdk.update_surface_viewport(view, resized)?;
            wait_title(&mut sdk, view, &format!("/{name} 240x160"))?;
            check_bounds(parent, resized)?;
            let child = renderer(parent)?;
            let point = LPARAM((20 << 16) | 20);
            unsafe {
                PostMessageW(Some(child), WM_MOUSEMOVE, WPARAM(0), point)?;
                PostMessageW(Some(child), WM_LBUTTONDOWN, WPARAM(1), point)?;
                PostMessageW(Some(child), WM_LBUTTONUP, WPARAM(0), point)?;
            }
            wait_title(&mut sdk, view, &format!("/{name} click true"))?;
            unsafe {
                PostMessageW(Some(child), WM_CHAR, WPARAM(b'K' as usize), LPARAM(1))?;
            }
            wait_title(&mut sdk, view, &format!("/{name} text K"))?;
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
        sdk.shutdown()?;
        unsafe {
            DestroyWindow(parent)?;
        }
        println!("Runtime shutdown returned and application parent closed");
        Ok(())
    }
}
