import React, {
  forwardRef,
  useEffect,
  useImperativeHandle,
  useRef,
} from 'react';
import { findNodeHandle, Platform, UIManager, type CodegenTypes, type HostComponent } from 'react-native';

import NativeExplorerView, {
  Commands as NativeExplorerViewCommands,
  type NativeExplorerViewProps,
} from './ExplorerViewNativeComponent';
import {
  createJavaScriptEvaluationLifecycleError,
  JavaScriptEvaluationRegistry,
} from './JavaScriptEvaluationRegistry';
import {
  JavaScriptDialogCoordinator,
  type JavaScriptDialogDismissedEvent,
  type JavaScriptDialogKind,
  type JavaScriptDialogRequest,
} from './JavaScriptDialogCoordinator';
import { sendMountedControllerCommand } from './MountedControllerCommand';
import { NavigationPolicyCoordinator } from './NavigationPolicyCoordinator';

/** Android allows an unanswered navigation after this long; iOS waits, as ExplorerKitFFI does. */
const ANDROID_NAVIGATION_DECISION_TIMEOUT_MS = 5000;
const explorerViewManagerConfig = UIManager.getViewManagerConfig('ExplorerView') as
  | {
      Commands?: {
        showContextMenu?: number;
      };
    }
  | undefined;
const SHOW_CONTEXT_MENU_COMMAND = explorerViewManagerConfig?.Commands?.showContextMenu;

/** Current URL from Servo `WebViewDelegate::notify_url_changed` on Android or `WKWebView.URL` on iOS. */
export type ExplorerViewUrlChangedEvent = Readonly<{
  url: string;
}>;

/** Page title from Servo `WebViewDelegate::notify_page_title_changed` on Android or `WKWebView.title` on iOS. */
export type ExplorerViewPageTitleChangedEvent = Readonly<{
  title: string | null;
}>;

/** Candidate URL from Servo `WebViewDelegate::request_navigation` or iOS `WKNavigationDelegate`. */
export type ExplorerViewShouldStartLoadRequest = Readonly<{
  url: string;
}>;

/**
 * React Native adapter event mapped from Servo
 * `WebViewDelegate::request_create_new` / `CreateNewWebViewRequest`.
 */
export type ExplorerViewCreateNewWebViewRequestedEvent = Readonly<{
  parentWebViewId: string;
  parentUrl: string | null;
  targetUrl: string | null;
  windowFeatures: string | null;
  policy: string;
}>;

/** Android-only status text from Servo `WebViewDelegate::notify_status_text_changed`. */
export type ExplorerViewStatusTextChangedEvent = Readonly<{
  status: string | null;
}>;

/** Shared load states derived from Servo `LoadStatus` or iOS `WKNavigationDelegate`. */
export type ExplorerViewLoadStatus = 'Started' | 'HeadParsed' | 'Complete';

/** Load-state notification from Servo on Android or the WKWebView adapter on iOS. */
export type ExplorerViewLoadStatusChangedEvent = Readonly<{
  status: ExplorerViewLoadStatus;
}>;

/** History state from Servo `WebViewDelegate::notify_history_changed` or `WKBackForwardList`. */
export type ExplorerViewHistoryChangedEvent = Readonly<{
  entries: ReadonlyArray<string>;
  current: CodegenTypes.Int32;
  canGoBack: boolean;
  canGoForward: boolean;
}>;

/** Focus state from Servo `WebViewDelegate::notify_focus_changed` or WKWebView responder state. */
export type ExplorerViewFocusChangedEvent = Readonly<{
  isFocused: boolean;
}>;

/** Android-only CSS cursor name from Servo `WebViewDelegate::notify_cursor_changed`. */
export type ExplorerViewCursor =
  | 'none'
  | 'default'
  | 'pointer'
  | 'context-menu'
  | 'help'
  | 'progress'
  | 'wait'
  | 'cell'
  | 'crosshair'
  | 'text'
  | 'vertical-text'
  | 'alias'
  | 'copy'
  | 'move'
  | 'no-drop'
  | 'not-allowed'
  | 'grab'
  | 'grabbing'
  | 'e-resize'
  | 'n-resize'
  | 'ne-resize'
  | 'nw-resize'
  | 's-resize'
  | 'se-resize'
  | 'sw-resize'
  | 'w-resize'
  | 'ew-resize'
  | 'ns-resize'
  | 'nesw-resize'
  | 'nwse-resize'
  | 'col-resize'
  | 'row-resize'
  | 'all-scroll'
  | 'zoom-in'
  | 'zoom-out';

/** Android-only cursor notification from Servo `WebViewDelegate::notify_cursor_changed`. */
export type ExplorerViewCursorChangedEvent = Readonly<{
  cursor: ExplorerViewCursor;
}>;

/** Android-only fullscreen state from Servo `WebViewDelegate::notify_fullscreen_state_changed`. */
export type ExplorerViewFullscreenChangedEvent = Readonly<{
  isFullscreen: boolean;
}>;

/** Android-only closure notification from Servo `WebViewDelegate::notify_closed`. */
export type ExplorerViewClosedEvent = Readonly<{}>;

/** Crash details: Servo `WebViewDelegate::notify_crashed` on Android, WebKit content-process termination on iOS. */
export type ExplorerViewCrashedEvent = Readonly<{
  reason: string;
  backtrace: string | null;
}>;

/** Package host error; this is adapter vocabulary, not a Servo delegate method. */
export type ExplorerViewErrorEvent = Readonly<{
  code: CodegenTypes.Int32;
  message: string;
}>;

/** Dialog kind mapped from Servo `SimpleDialog` on Android or `WKUIDelegate` on iOS. */
export type ExplorerViewJavaScriptDialogKind = JavaScriptDialogKind;
/** Package-owned notification that a pending Android or iOS dialog was dismissed. */
export type ExplorerViewJavaScriptDialogDismissedEvent = JavaScriptDialogDismissedEvent;
/** Package request wrapping Servo `SimpleDialog` on Android or a `WKUIDelegate` dialog on iOS. */
export type ExplorerViewJavaScriptDialogRequest = JavaScriptDialogRequest;

/** Android-only context category derived from Servo context-menu element information. */
export type ContextMenuElementContextType = 'text' | 'link' | 'image' | 'input' | 'default';
/** Android-only origin of a context-menu item: Servo or the React Native app. */
export type ContextMenuItemSource = 'servo' | 'app';

/** Android-only Servo context-menu target information normalized by the package adapter. */
export type ContextMenuElementInformation = Readonly<{
  isLink: boolean;
  isImage: boolean;
  isEditableText: boolean;
  hasSelection: boolean;
  linkUrl: string | null;
  imageUrl: string | null;
  contextType: ContextMenuElementContextType;
}>;

/** Android-only Servo or app-provided context-menu item. */
export type ContextMenuItem =
  | Readonly<{
      type?: 'item';
      source?: ContextMenuItemSource;
      label: string;
      action: string;
      enabled?: boolean;
    }>
  | Readonly<{
      type: 'separator';
      source?: ContextMenuItemSource;
    }>;

/** Android-only package hook for replacing Servo context-menu items before native presentation. */
export type ExplorerViewBeforeShowContextMenuEvent = Readonly<{
  element: ContextMenuElementInformation;
  servoItems: ReadonlyArray<ContextMenuItem>;
  show(items: ReadonlyArray<ContextMenuItem>): void;
}>;

/** Android-only package event for a selected native context-menu item. */
export type ExplorerViewContextMenuItemSelectedEvent = Readonly<{
  item: ContextMenuItem;
  element: ContextMenuElementInformation;
}>;

/**
 * Props for the ExplorerView component.
 *
 * Event handlers receive direct events from the platform's native engine adapter.
 * @see https://github.com/KeplerBrowser/ExplorerKit/blob/main/docs/reference/capabilities.md
 */
export interface ExplorerViewProps
  extends Omit<
    NativeExplorerViewProps,
    | 'url'
    | 'useReactNativeJavaScriptDialogs'
    | 'useReactNativeContextMenus'
    | 'onUrlChanged'
    | 'onPageTitleChanged'
    | 'onStatusTextChanged'
    | 'onLoadStatusChanged'
    | 'onHistoryChanged'
    | 'onFocusChanged'
    | 'onCursorChanged'
    | 'onFullscreenChanged'
    | 'onClosed'
    | 'onCrashed'
    | 'onError'
    | 'onJavaScriptEvaluationResult'
    | 'onControllerReady'
    | 'useReactNativeOnShouldStartLoadWithRequest'
    | 'onShouldStartLoadWithRequestRequested'
    | 'onCreateNewWebViewRequested'
    | 'onJavaScriptDialogRequested'
    | 'onJavaScriptDialogDismissed'
    | 'onContextMenuRequested'
    | 'onContextMenuItemSelected'
  > {
  /** Initial and controlled URL; Android calls Servo `WebView::load`, while iOS calls `WKWebView.load(_:)`. */
  url: string;
  /** Fires when Servo `notify_url_changed` or observed `WKWebView.URL` changes. Android and iOS. */
  onUrlChanged?: CodegenTypes.DirectEventHandler<ExplorerViewUrlChangedEvent>;
  /** Fires from Servo `notify_page_title_changed` or observed `WKWebView.title`. Android and iOS. */
  onPageTitleChanged?: CodegenTypes.DirectEventHandler<ExplorerViewPageTitleChangedEvent>;
  /** Fires from Servo `notify_status_text_changed`. Android only. */
  onStatusTextChanged?: CodegenTypes.DirectEventHandler<ExplorerViewStatusTextChangedEvent>;
  /** Fires from Servo `notify_load_status_changed` or iOS navigation delegate state. Android and iOS. */
  onLoadStatusChanged?: CodegenTypes.DirectEventHandler<ExplorerViewLoadStatusChangedEvent>;
  /** Fires from Servo `notify_history_changed` or the WKWebView back-forward list. Android and iOS. */
  onHistoryChanged?: CodegenTypes.DirectEventHandler<ExplorerViewHistoryChangedEvent>;
  /** Fires from Servo `notify_focus_changed` or WKWebView responder changes. Android and iOS. */
  onFocusChanged?: CodegenTypes.DirectEventHandler<ExplorerViewFocusChangedEvent>;
  /** Fires from Servo `notify_cursor_changed`. Android only. */
  onCursorChanged?: CodegenTypes.DirectEventHandler<ExplorerViewCursorChangedEvent>;
  /** Fires from Servo `notify_fullscreen_state_changed`. Android only. */
  onFullscreenChanged?: CodegenTypes.DirectEventHandler<ExplorerViewFullscreenChangedEvent>;
  /** Fires from Servo `notify_closed`. Android only. */
  onClosed?: CodegenTypes.DirectEventHandler<ExplorerViewClosedEvent>;
  /** Fires from Servo `notify_crashed`. Android only. */
  onCrashed?: CodegenTypes.DirectEventHandler<ExplorerViewCrashedEvent>;
  /** Reports package host errors not represented by a specific Servo delegate event. Android only. */
  onError?: CodegenTypes.DirectEventHandler<ExplorerViewErrorEvent>;
  /** Decides Servo `request_navigation` or WKNavigationDelegate policy. Android and iOS; failures default to allow. */
  onShouldStartLoadWithRequest?: (
    request: ExplorerViewShouldStartLoadRequest
  ) => boolean | Promise<boolean>;
  /**
   * RN adapter event for create-new-webview requests, from Servo on Android and WebKit on iOS.
   * This prop name is not a Servo crate API.
   */
  onCreateNewWebViewRequested?: CodegenTypes.DirectEventHandler<ExplorerViewCreateNewWebViewRequestedEvent>;
  /** Handles Servo `SimpleDialog` or WKUIDelegate alert, confirm, and prompt requests. Android and iOS. */
  onJavaScriptDialog?: (request: ExplorerViewJavaScriptDialogRequest) => void;
  /** Receives package-owned pending-dialog dismissal notifications. Android and iOS. */
  onJavaScriptDialogDismissed?: (event: ExplorerViewJavaScriptDialogDismissedEvent) => void;
  /** Replaces Servo context-menu items before Android native presentation. Android only. */
  onBeforeShowContextMenu?: (
    event: ExplorerViewBeforeShowContextMenuEvent
  ) => Promise<void> | void;
  /** Handles selection of an Android native context-menu item. Android only. */
  onContextMenuItemSelected?: (
    event: ExplorerViewContextMenuItemSelectedEvent
  ) => Promise<void> | void;
}

/** Mounted commands supported by the Android Servo and iOS WKWebView adapters. */
export interface ExplorerViewHandle {
  /** Loads a URL with Servo `WebView::load` on Android or `WKWebView.load(_:)` on iOS. */
  loadUrl(url: string): void;
  /** Calls Servo `WebView::reload` on Android or `WKWebView.reload` on iOS. */
  reload(): void;
  /** Calls Servo `WebView::go_back(1)` on Android or `WKWebView.goBack` on iOS. */
  goBack(): void;
  /** Calls Servo `WebView::go_forward(1)` on Android or `WKWebView.goForward` on iOS. */
  goForward(): void;
  /** Calls Servo `WebView::focus` on Android or `becomeFirstResponder` on iOS. */
  focus(): void;
  /** Calls Servo `WebView::blur` on Android or `resignFirstResponder` on iOS. */
  blur(): void;
  /** Evaluates with Servo `WebView::evaluate_javascript` or `WKWebView.evaluateJavaScript`, returning tagged JSON. */
  evaluateJavaScript(script: string): Promise<string>;
}

type NativeRef = React.ElementRef<HostComponent<NativeExplorerViewProps>>;

type NativeContextMenuElementInformation = Readonly<{
  isLink: boolean;
  isImage: boolean;
  isEditableText: boolean;
  hasSelection: boolean;
  linkUrl: string | null;
  imageUrl: string | null;
  contextType: string;
}>;

type NativeContextMenuItem = Readonly<{
  type: string;
  source: string;
  label: string | null;
  action: string | null;
  enabled: boolean;
}>;

function createUnsupportedPlatformError(platform: string): Error {
  return new Error(
    `'react-native-explorerkit' currently supports Android and iOS. Received unsupported platform '${platform}'.`
  );
}

function normalizeContextMenuElementInformation(
  element: NativeContextMenuElementInformation
): ContextMenuElementInformation {
  return Object.freeze({
    isLink: element.isLink,
    isImage: element.isImage,
    isEditableText: element.isEditableText,
    hasSelection: element.hasSelection,
    linkUrl: element.linkUrl,
    imageUrl: element.imageUrl,
    contextType: element.contextType as ContextMenuElementContextType,
  });
}

function normalizeContextMenuItem(item: NativeContextMenuItem): ContextMenuItem {
  if (item.type === 'separator') {
    return Object.freeze({
      type: 'separator',
      source: item.source as ContextMenuItemSource,
    });
  }

  return Object.freeze({
    type: 'item',
    source: item.source as ContextMenuItemSource,
    label: item.label ?? '',
    action: item.action ?? '',
    enabled: item.enabled,
  });
}

function serializeContextMenuItem(item: ContextMenuItem): Record<string, unknown> {
  if (item.type === 'separator') {
    return { type: 'separator', source: 'app' };
  }

  return {
    type: 'item',
    source: 'app',
    label: item.label,
    action: item.action,
    enabled: item.enabled ?? true,
  };
}

function parseContextMenuElementInformation(json: string): ContextMenuElementInformation {
  return normalizeContextMenuElementInformation(
    JSON.parse(json) as NativeContextMenuElementInformation
  );
}

function parseContextMenuItems(json: string): ReadonlyArray<ContextMenuItem> {
  const items = JSON.parse(json) as NativeContextMenuItem[];
  return Object.freeze(items.map((item) => normalizeContextMenuItem(item)));
}

function createControllerCommandPayload(
  command: string,
  payload: Record<string, unknown> = {}
): Record<string, unknown> {
  return {
    version: 1,
    command,
    ...payload,
  };
}

function createControllerCommandJson(
  command: string,
  payload: Record<string, unknown> = {}
): string {
  return JSON.stringify(createControllerCommandPayload(command, payload));
}

/** Fabric web view backed by Servo on Android and WKWebView on iOS. */
export const ExplorerView = forwardRef<ExplorerViewHandle, ExplorerViewProps>(
  function ExplorerView(props, ref) {
    const {
      onJavaScriptDialog,
      onJavaScriptDialogDismissed,
      onShouldStartLoadWithRequest,
      onBeforeShowContextMenu,
      onContextMenuItemSelected,
      ...nativeProps
    } = props;
    const nativeRef = useRef<NativeRef>(null);
    const javaScriptDialogCoordinatorRef = useRef<JavaScriptDialogCoordinator | null>(
      null
    );
    const navigationPolicyCoordinatorRef = useRef<NavigationPolicyCoordinator | null>(
      null
    );
    const pendingContextMenusRef = useRef<Set<string>>(new Set());
    const javaScriptEvaluationRegistryRef = useRef(
      new JavaScriptEvaluationRegistry()
    );

    const dispatchViewManagerCommand = (
      commandId: number | undefined,
      args: ReadonlyArray<unknown>
    ): boolean => {
      const nativeView = nativeRef.current;
      if (!nativeView) {
        return false;
      }

      const nativeViewTag = findNodeHandle(nativeView);
      if (nativeViewTag == null || commandId == null) {
        return false;
      }

      try {
        UIManager.dispatchViewManagerCommand(nativeViewTag, commandId, [...args]);
        return true;
      } catch {
        return false;
      }
    };

    const sendControllerCommand = (commandJson: string): boolean => {
      return sendMountedControllerCommand(
        nativeRef.current,
        commandJson,
        NativeExplorerViewCommands
      );
    };

    if (javaScriptDialogCoordinatorRef.current == null) {
      javaScriptDialogCoordinatorRef.current = new JavaScriptDialogCoordinator(
        (dialogId, confirmed, promptValue) => {
          sendControllerCommand(
            createControllerCommandJson('resolveSimpleDialog', {
              dialogId,
              confirmed,
              promptValue,
            })
          );
        }
      );
    }

    if (navigationPolicyCoordinatorRef.current == null) {
      navigationPolicyCoordinatorRef.current = new NavigationPolicyCoordinator(
        (navigationId, allow) => {
          sendControllerCommand(
            createControllerCommandJson('resolveNavigationRequest', {
              navigationId,
              allow,
            })
          );
        },
        Platform.OS === 'android' ? ANDROID_NAVIGATION_DECISION_TIMEOUT_MS : null
      );
    }

    useImperativeHandle(ref, () => ({
      loadUrl(url: string) {
        sendControllerCommand(createControllerCommandJson('loadUrl', { url }));
      },
      reload() {
        sendControllerCommand(createControllerCommandJson('reload'));
      },
      goBack() {
        sendControllerCommand(createControllerCommandJson('goBack'));
      },
      goForward() {
        sendControllerCommand(createControllerCommandJson('goForward'));
      },
      focus() {
        sendControllerCommand(createControllerCommandJson('focus'));
      },
      blur() {
        sendControllerCommand(createControllerCommandJson('blur'));
      },
      evaluateJavaScript(script: string) {
        const { evaluationId, promise } =
          javaScriptEvaluationRegistryRef.current.createPendingEvaluation();
        const sent = sendControllerCommand(
          createControllerCommandJson('evaluateJavaScript', {
            evaluationId,
            script,
          })
        );

        if (!sent) {
          javaScriptEvaluationRegistryRef.current.rejectPendingEvaluation(
            evaluationId,
            createJavaScriptEvaluationLifecycleError(
              'ExplorerView is not mounted, so JavaScript evaluation could not be dispatched.'
            )
          );
        }

        return promise;
      },
    }), []);

    useEffect(() => {
      return () => {
        javaScriptEvaluationRegistryRef.current.rejectAll(
          createJavaScriptEvaluationLifecycleError(
            'ExplorerView unmounted before JavaScript evaluation completed.'
          )
        );
        javaScriptDialogCoordinatorRef.current?.dismissAllPending();
        navigationPolicyCoordinatorRef.current?.allowAllPending();
      };
    }, []);

    if (Platform.OS !== 'android' && Platform.OS !== 'ios') {
      throw createUnsupportedPlatformError(Platform.OS);
    }

    const showContextMenu = (
      contextMenuId: string,
      items: ReadonlyArray<ContextMenuItem>
    ) => {
      if (!pendingContextMenusRef.current.has(contextMenuId)) {
        return;
      }

      pendingContextMenusRef.current.delete(contextMenuId);
      dispatchViewManagerCommand(SHOW_CONTEXT_MENU_COMMAND, [
        contextMenuId,
        items.map(serializeContextMenuItem),
      ]);
    };

    const handleNavigationPolicyRequest = (
      nativeEvent: Readonly<{ navigationId: string; url: string }>
    ) => {
      navigationPolicyCoordinatorRef.current?.handleRequest(
        nativeEvent,
        onShouldStartLoadWithRequest
      );
    };

    return (
      <NativeExplorerView
        ref={nativeRef}
        {...(nativeProps as NativeExplorerViewProps)}
        useReactNativeJavaScriptDialogs={Boolean(onJavaScriptDialog)}
        useReactNativeContextMenus={Boolean(onBeforeShowContextMenu)}
        useReactNativeOnShouldStartLoadWithRequest={Boolean(onShouldStartLoadWithRequest)}
        onJavaScriptEvaluationResult={(event) => {
          javaScriptEvaluationRegistryRef.current.settleEvaluation(event.nativeEvent);
        }}
        onShouldStartLoadWithRequestRequested={(event) => {
          handleNavigationPolicyRequest(event.nativeEvent);
        }}
        onJavaScriptDialogRequested={(event) => {
          javaScriptDialogCoordinatorRef.current?.handleRequest(
            event.nativeEvent,
            onJavaScriptDialog
          );
        }}
        onJavaScriptDialogDismissed={(event) => {
          javaScriptDialogCoordinatorRef.current?.handleDismissed(
            event.nativeEvent.dialogId
          );
          onJavaScriptDialogDismissed?.(event.nativeEvent);
        }}
        onContextMenuRequested={(event) => {
          const nativeEvent = event.nativeEvent;
          const element = parseContextMenuElementInformation(nativeEvent.elementJson);
          const servoItems = parseContextMenuItems(nativeEvent.servoItemsJson);
          pendingContextMenusRef.current.add(nativeEvent.contextMenuId);

          if (!onBeforeShowContextMenu) {
            showContextMenu(nativeEvent.contextMenuId, []);
            return;
          }

          let shown = false;
          const show = (items: ReadonlyArray<ContextMenuItem>) => {
            if (shown) {
              return;
            }

            shown = true;
            showContextMenu(nativeEvent.contextMenuId, items);
          };

          Promise.resolve(
            onBeforeShowContextMenu({
              element,
              servoItems,
              show,
            })
          )
            .then(() => {
              if (!shown) {
                show([]);
              }
            })
            .catch((error) => {
              if (!shown) {
                show([]);
              }
              console.error('Failed to prepare context menu', error);
            });
        }}
        onContextMenuItemSelected={(event) => {
          const nativeEvent = event.nativeEvent;
          const payload: ExplorerViewContextMenuItemSelectedEvent = Object.freeze({
            item: normalizeContextMenuItem(
              JSON.parse(nativeEvent.itemJson) as NativeContextMenuItem
            ),
            element: parseContextMenuElementInformation(nativeEvent.elementJson),
          });
          void Promise.resolve(onContextMenuItemSelected?.(payload)).catch((error) => {
            console.error('Failed to handle context menu item selection', error);
          });
        }}
      />
    );
  }
);
