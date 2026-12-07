// ───Onuron OS WebView2 (Evergreen Chromium) Embedded Browser & Per-App Sandboxed Runtime
// Uses Microsoft WebView2 COM API with isolated User Data Folders per package
#![allow(dead_code, unused_variables, unused_imports)]

#[cfg(target_os = "windows")]
pub mod chromium {
    use std::path::Path;
    use std::sync::{mpsc, Arc, Mutex};

    use webview2_com::{
        wait_with_pump, CoreWebView2EnvironmentOptions,
        CreateCoreWebView2ControllerCompletedHandler,
        CreateCoreWebView2EnvironmentCompletedHandler, DocumentTitleChangedEventHandler,
        NavigationCompletedEventHandler, NavigationStartingEventHandler,
        SourceChangedEventHandler, WebResourceRequestedEventHandler,
        Microsoft::Web::WebView2::Win32::{
            CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
            ICoreWebView2Environment, ICoreWebView2EnvironmentOptions,
            ICoreWebView2NavigationCompletedEventArgs, ICoreWebView2Settings2,
            ICoreWebView2WebResourceRequestedEventArgs, COREWEBVIEW2_WEB_ERROR_STATUS,
            COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED,
            COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED,
            COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET,
            COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED,
            COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED,
            COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED,
            COREWEBVIEW2_WEB_ERROR_STATUS_REDIRECT_FAILED,
            COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE,
            COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT,
            COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        },
    };
    use windows::{
        core::{Interface, PCWSTR, PWSTR},
        Win32::{
            Foundation::{BOOL, E_POINTER, HWND, RECT},
            System::{
                Com::{CoInitializeEx, COINIT_APARTMENTTHREADED},
                WinRT::EventRegistrationToken,
            },
        },
    };

    const MOBILE_USER_AGENT: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";
    const DESKTOP_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

    /// What the shell needs to know about the live page.
    ///
    /// WebView2 raises its events on the WebView2 thread, so the handlers write
    /// into this shared cell and the UI loop reads it once per frame. Without
    /// it the toolbar could only show whatever URL was typed, never where the
    /// page actually ended up after a redirect or an in-page link.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct NavState {
        pub url: String,
        pub title: String,
        pub is_loading: bool,
        pub can_back: bool,
        pub can_forward: bool,
        /// Last navigation failure, already turned into a human-readable reason.
        pub last_error: Option<String>,
        /// Bumped on every change so the UI can skip identical work.
        pub revision: u64,
    }

    pub type NavShared = Arc<Mutex<NavState>>;

    fn nav_update(nav: &NavShared, f: impl FnOnce(&mut NavState)) {
        if let Ok(mut guard) = nav.lock() {
            f(&mut guard);
            guard.revision = guard.revision.wrapping_add(1);
        }
    }

    fn document_title_of(webview: &ICoreWebView2) -> Option<String> {
        unsafe {
            let mut title = PWSTR::null();
            if webview.DocumentTitle(&mut title).is_ok() && !title.is_null() {
                let text = take_com_string(title);
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }

    /// Copy a COM-allocated UTF-16 string out and free it.
    fn take_com_string(value: PWSTR) -> String {
        if value.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        unsafe {
            while *value.0.add(len) != 0 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(value.0, len));
            windows::Win32::System::Com::CoTaskMemFree(Some(value.0 as *const _));
            text
        }
    }

    fn can_go_back_of(webview: &ICoreWebView2) -> bool {
        let mut value = BOOL(0);
        unsafe { webview.CanGoBack(&mut value) }.is_ok() && value.as_bool()
    }

    fn can_go_forward_of(webview: &ICoreWebView2) -> bool {
        let mut value = BOOL(0);
        unsafe { webview.CanGoForward(&mut value) }.is_ok() && value.as_bool()
    }

    /// A failed navigation must say why. The raw status enum is meaningless in
    /// a status bar, so map it to the reason a person can act on.
    fn web_error_text(status: COREWEBVIEW2_WEB_ERROR_STATUS) -> String {
        let code = status.0;
        let text = if code == COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED.0 {
            "host not found (DNS)"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT.0 {
            "cannot connect (refused)"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT.0 {
            "timed out"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED.0 {
            "disconnected"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE.0 {
            "server unreachable"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED.0 {
            "connection aborted"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET.0 {
            "connection reset"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED.0 {
            "TLS: certificate expired"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID.0 {
            "TLS: invalid certificate"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED.0 {
            "TLS: certificate revoked"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT.0 {
            "TLS: certificate name mismatch"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_REDIRECT_FAILED.0 {
            "redirect failed"
        } else if code == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED.0 {
            "cancelled"
        } else {
            "navigation failed"
        };
        text.to_string()
    }

    pub struct NilBrowser {
        pub controller: ICoreWebView2Controller,
        pub webview: ICoreWebView2,
        pub is_visible: bool,
        nav: NavShared,
    }

    unsafe impl Send for NilBrowser {}
    unsafe impl Sync for NilBrowser {}

    pub fn create_embedded_browser(
        parent_hwnd: isize,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        url: &str,
    ) -> windows::core::Result<NilBrowser> {
        let default_dir = std::env::temp_dir()
            .join("onuron_webview_sandboxes")
            .join("org.onuron.browser");
        create_isolated_webview(parent_hwnd, &default_dir, x, y, w, h, url)
    }

    pub fn create_isolated_webview(
        parent_hwnd: isize,
        user_data_dir: &Path,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        url: &str,
    ) -> windows::core::Result<NilBrowser> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let _ = std::fs::create_dir_all(user_data_dir);

        let parent = HWND(parent_hwnd as *mut _);
        let url_str = url.to_string();
        let nav: NavShared = Arc::new(Mutex::new(NavState::default()));

        // Create WebView2 Environment with isolated user_data_dir and Android Mobile User-Agent
        let env = create_environment(Some(user_data_dir))?;

        // Create Controller embedded into parent HWND
        let controller = create_controller(parent, &env)?;

        // Set bounds: position at (x, y, w, h) inside parent window and apply mobile zoom factor
        let bounds = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        unsafe {
            controller.SetBounds(bounds)?;
            let _ = controller.SetZoomFactor(0.95);
            controller.SetIsVisible(true)?;
        }

        // Get ICoreWebView2, apply native User-Agent & Client Hints (for non-WhatsApp
        // mobile sandboxes), inject responsive mobile viewport + touch overrides, and navigate.
        let webview = unsafe { controller.CoreWebView2()? };
        install_navigation_handlers(&webview, &nav);
        let is_whatsapp = user_data_dir.to_string_lossy().contains("whatsapp");
        if let Ok(settings) = unsafe { webview.Settings() } {
            let _ = unsafe { settings.SetIsBuiltInErrorPageEnabled(true) };
            if let Ok(settings2) = settings.cast::<ICoreWebView2Settings2>() {
                let target_ua = if is_whatsapp {
                    DESKTOP_USER_AGENT
                } else {
                    MOBILE_USER_AGENT
                };
                let ua_wide: Vec<u16> = target_ua.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = unsafe { settings2.SetUserAgent(PCWSTR(ua_wide.as_ptr())) };
            }
        }
        if !is_whatsapp {
            let all_urls: Vec<u16> = "*".encode_utf16().chain(std::iter::once(0)).collect();
            let _ = unsafe {
                webview.AddWebResourceRequestedFilter(
                    PCWSTR(all_urls.as_ptr()),
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                )
            };
            let handler = WebResourceRequestedEventHandler::create(Box::new(
                move |_sender, args: Option<ICoreWebView2WebResourceRequestedEventArgs>| {
                    if let Some(args) = args {
                        if let Ok(req) = unsafe { args.Request() } {
                            if let Ok(headers) = unsafe { req.Headers() } {
                                let set_hdr = |k: &str, v: &str| {
                                    let kw: Vec<u16> =
                                        k.encode_utf16().chain(std::iter::once(0)).collect();
                                    let vw: Vec<u16> =
                                        v.encode_utf16().chain(std::iter::once(0)).collect();
                                    let _ = unsafe {
                                        headers
                                            .SetHeader(PCWSTR(kw.as_ptr()), PCWSTR(vw.as_ptr()))
                                    };
                                };
                                set_hdr("User-Agent", MOBILE_USER_AGENT);
                                set_hdr("Sec-CH-UA-Mobile", "?1");
                                set_hdr("Sec-CH-UA-Platform", "\"Android\"");
                            }
                        }
                    }
                    Ok(())
                },
            ));
            let mut token = EventRegistrationToken::default();
            let _ = unsafe { webview.add_WebResourceRequested(&handler, &mut token) };
        }
        let init_js = if is_whatsapp {
            "(() => { \
                try { \
                    Object.defineProperty(navigator, 'userAgent', { get: () => 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36' }); \
                    Object.defineProperty(navigator, 'platform', { get: () => 'Linux x86_64' }); \
                    window.open = function(url) { if (url) { window.location.href = url; } return window; }; \
                } catch (_) {} \
            })();"
        } else {
            "(() => { \
                try { \
                    Object.defineProperty(navigator, 'userAgent', { get: () => 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36' }); \
                    Object.defineProperty(navigator, 'platform', { get: () => 'Linux armv8l' }); \
                    Object.defineProperty(navigator, 'maxTouchPoints', { get: () => 5 }); \
                    Object.defineProperty(navigator, 'userAgentData', { get: () => ({ brands: [{ brand: 'Chromium', version: '131' }, { brand: 'Google Chrome', version: '131' }], mobile: true, platform: 'Android', getHighEntropyValues: async () => ({ platform: 'Android', platformVersion: '14.0.0', model: 'Pixel 8', mobile: true, uaFullVersion: '131.0.0.0' }) }) }); \
                    window.open = function(url) { if (url) { window.location.href = url; } return window; }; \
                } catch (_) {} \
                document.addEventListener('click', (e) => { \
                    const a = e.target && e.target.closest ? e.target.closest('a[target=\"_blank\"]') : null; \
                    if (a && a.href) { a.removeAttribute('target'); } \
                }, true); \
                const applyMobileViewport = () => { \
                    if (!document.head) return; \
                    let vp = document.querySelector('meta[name=\"viewport\"]'); \
                    if (!vp) { \
                        vp = document.createElement('meta'); \
                        vp.name = 'viewport'; \
                        document.head.appendChild(vp); \
                    } \
                    if (!vp.content || !vp.content.includes('width=device-width')) { \
                        vp.content = 'width=device-width, initial-scale=1.0, maximum-scale=1.0, user-scalable=no'; \
                    } \
                    if (!document.getElementById('onuron-mobile-fit')) { \
                        const s = document.createElement('style'); \
                        s.id = 'onuron-mobile-fit'; \
                        s.textContent = 'html, body { max-width: 100vw !important; overflow-x: hidden !important; box-sizing: border-box !important; } img, video, canvas, iframe { max-width: 100% !important; }'; \
                        document.head.appendChild(s); \
                    } \
                }; \
                applyMobileViewport(); \
                document.addEventListener('DOMContentLoaded', applyMobileViewport); \
            })();"
        };
        if is_whatsapp {
            unsafe {
                let _ = controller.SetZoomFactor(0.62);
            }
        }
        let mut js_wide: Vec<u16> = init_js.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = webview.AddScriptToExecuteOnDocumentCreated(PWSTR(js_wide.as_mut_ptr()), None);
            if let Some(html) = url_str.strip_prefix("html:") {
                let mut html_wide: Vec<u16> =
                    html.encode_utf16().chain(std::iter::once(0)).collect();
                webview.NavigateToString(PWSTR(html_wide.as_mut_ptr()))?;
            } else {
                let mut url_wide: Vec<u16> =
                    url_str.encode_utf16().chain(std::iter::once(0)).collect();
                webview.Navigate(PWSTR(url_wide.as_mut_ptr()))?;
            }
        }

        Ok(NilBrowser {
            controller,
            webview,
            is_visible: true,
            nav,
        })
    }

    /// Track the real page: URL as navigated (not as typed), loading state,
    /// history availability and navigation failures.
    fn install_navigation_handlers(webview: &ICoreWebView2, nav: &NavShared) {
        // NavigationStarting: the URL the engine is actually going to.
        let n = Arc::clone(nav);
        let starting = NavigationStartingEventHandler::create(Box::new(move |_sender, args| {
            if let Some(args) = args {
                let mut uri = PWSTR::null();
                if unsafe { args.Uri(&mut uri) }.is_ok() && !uri.is_null() {
                    let uri = take_com_string(uri);
                    nav_update(&n, |s| {
                        s.url = uri;
                        s.is_loading = true;
                        s.last_error = None;
                    });
                }
            }
            Ok(())
        }));
        let mut token = EventRegistrationToken::default();
        let _ = unsafe { webview.add_NavigationStarting(&starting, &mut token) };

        // SourceChanged: the final URL, after redirects.
        let n = Arc::clone(nav);
        let source = SourceChangedEventHandler::create(Box::new(move |sender, _args| {
            if let Some(webview) = sender {
                let mut uri = PWSTR::null();
                if unsafe { webview.Source(&mut uri) }.is_ok() && !uri.is_null() {
                    let uri = take_com_string(uri);
                    nav_update(&n, |s| s.url = uri);
                }
            }
            Ok(())
        }));
        let mut token = EventRegistrationToken::default();
        let _ = unsafe { webview.add_SourceChanged(&source, &mut token) };

        // DocumentTitleChanged: keep the tab title in step with the page.
        let n = Arc::clone(nav);
        let title = DocumentTitleChangedEventHandler::create(Box::new(
            move |sender, _args: Option<windows::core::IUnknown>| {
                if let Some(webview) = sender {
                    if let Some(text) = document_title_of(&webview) {
                        nav_update(&n, |s| s.title = text);
                    }
                }
                Ok(())
            },
        ));
        let mut token = EventRegistrationToken::default();
        let _ = unsafe { webview.add_DocumentTitleChanged(&title, &mut token) };

        // NavigationCompleted: loading ends and either a title or a reason.
        let n = Arc::clone(nav);
        let completed = NavigationCompletedEventHandler::create(Box::new(
            move |sender, args: Option<ICoreWebView2NavigationCompletedEventArgs>| {
                let mut failure: Option<String> = None;
                if let Some(args) = args {
                    let mut success = BOOL(0);
                    let ok = unsafe { args.IsSuccess(&mut success) }.is_ok() && success.as_bool();
                    if !ok {
                        let mut status = COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
                        let _ = unsafe { args.WebErrorStatus(&mut status) };
                        failure = Some(web_error_text(status));
                    }
                }
                let mut can_back = false;
                let mut can_forward = false;
                let mut page_title = None;
                if let Some(webview) = sender {
                    can_back = can_go_back_of(&webview);
                    can_forward = can_go_forward_of(&webview);
                    page_title = document_title_of(&webview);
                }
                nav_update(&n, |s| {
                    s.is_loading = false;
                    s.last_error = failure;
                    s.can_back = can_back;
                    s.can_forward = can_forward;
                    if let Some(t) = page_title {
                        s.title = t;
                    }
                });
                Ok(())
            },
        ));
        let mut token = EventRegistrationToken::default();
        let _ = unsafe { webview.add_NavigationCompleted(&completed, &mut token) };
    }

    pub fn set_bounds(
        browser: &NilBrowser,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) -> windows::core::Result<()> {
        let bounds = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        unsafe {
            browser.controller.SetBounds(bounds)?;
        }
        Ok(())
    }

    pub fn set_visible(browser: &mut NilBrowser, visible: bool) -> windows::core::Result<()> {
        if browser.is_visible != visible {
            browser.is_visible = visible;
            unsafe {
                browser.controller.SetIsVisible(visible)?;
            }
        }
        Ok(())
    }

    pub fn navigate_to(browser: &NilBrowser, url: &str) -> windows::core::Result<()> {
        // Reflect the intent immediately: the omnibar must not keep showing the
        // previous address while the engine is still starting the request.
        nav_update(&browser.nav, |s| {
            if !url.starts_with("html:") {
                s.url = url.to_string();
            }
            s.is_loading = true;
            s.last_error = None;
        });
        unsafe {
            if let Some(html) = url.strip_prefix("html:") {
                let mut html_wide: Vec<u16> =
                    html.encode_utf16().chain(std::iter::once(0)).collect();
                browser
                    .webview
                    .NavigateToString(PWSTR(html_wide.as_mut_ptr()))?;
            } else {
                let mut url_wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
                browser.webview.Navigate(PWSTR(url_wide.as_mut_ptr()))?;
            }
        }
        Ok(())
    }

    pub fn get_document_title(browser: &NilBrowser) -> Option<String> {
        document_title_of(&browser.webview)
    }

    /// Snapshot of the live page state for the shell's toolbar.
    pub fn nav_state(browser: &NilBrowser) -> NavState {
        browser
            .nav
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn can_go_back(browser: &NilBrowser) -> bool {
        can_go_back_of(&browser.webview)
    }

    pub fn can_go_forward(browser: &NilBrowser) -> bool {
        can_go_forward_of(&browser.webview)
    }

    /// Go back one entry. Returns whether the engine actually moved: at the
    /// start of its history the shell closes the page instead of pretending.
    pub fn back(browser: &NilBrowser) -> bool {
        if !can_go_back(browser) {
            return false;
        }
        unsafe { browser.webview.GoBack().is_ok() }
    }

    pub fn forward(browser: &NilBrowser) -> bool {
        if !can_go_forward(browser) {
            return false;
        }
        unsafe { browser.webview.GoForward().is_ok() }
    }

    /// Switch the documented user agent and reload so the site re-serves the
    /// matching layout (mobile site vs. desktop site).
    pub fn set_user_agent(browser: &NilBrowser, ua: &str) -> windows::core::Result<()> {
        if let Ok(settings) = unsafe { browser.webview.Settings() } {
            if let Ok(settings2) = settings.cast::<ICoreWebView2Settings2>() {
                let wide: Vec<u16> = ua.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe { settings2.SetUserAgent(PCWSTR(wide.as_ptr()))? };
            }
        }
        unsafe { browser.webview.Reload()? };
        Ok(())
    }

    pub fn set_zoom(browser: &NilBrowser, factor: f64) -> windows::core::Result<()> {
        unsafe { browser.controller.SetZoomFactor(factor) }
    }

    pub fn reload(browser: &NilBrowser) -> windows::core::Result<()> {
        nav_update(&browser.nav, |s| s.is_loading = true);
        unsafe {
            browser.webview.Reload()?;
        }
        Ok(())
    }

    pub fn eval_js(browser: &NilBrowser, script: &str) -> windows::core::Result<()> {
        let mut js_wide: Vec<u16> = script.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            browser
                .webview
                .ExecuteScript(PWSTR(js_wide.as_mut_ptr()), None)?;
        }
        Ok(())
    }

    fn create_environment(
        user_data_dir: Option<&Path>,
    ) -> windows::core::Result<ICoreWebView2Environment> {
        let (tx, rx) = mpsc::channel();
        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |_err, env: Option<ICoreWebView2Environment>| {
                let result = env.ok_or_else(|| windows::core::Error::from(E_POINTER));
                let _ = tx.send(result);
                Ok(())
            },
        ));

        let options = CoreWebView2EnvironmentOptions::default();
        let is_desktop_ua = user_data_dir
            .map(|d| d.to_string_lossy().contains("whatsapp"))
            .unwrap_or(false);
        unsafe {
            if is_desktop_ua {
                options.set_additional_browser_arguments(
                    format!("--enable-features=OverlayScrollbar,FluentOverlayScrollbars --enable-blink-features=ScrollbarColor --user-agent=\"{DESKTOP_USER_AGENT}\""),
                );
            } else {
                options.set_additional_browser_arguments(
                    format!("--enable-features=OverlayScrollbar,FluentOverlayScrollbars --enable-blink-features=ScrollbarColor --user-agent=\"{MOBILE_USER_AGENT}\""),
                );
            }
        }
        let env_options: ICoreWebView2EnvironmentOptions = options.into();

        unsafe {
            if let Some(dir) = user_data_dir {
                let mut dir_wide: Vec<u16> = dir
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                CreateCoreWebView2EnvironmentWithOptions(
                    None,
                    PWSTR(dir_wide.as_mut_ptr()),
                    &env_options,
                    &handler,
                )?;
            } else {
                CreateCoreWebView2EnvironmentWithOptions(None, None, &env_options, &handler)?;
            }
        }
        wait_with_pump(rx).map_err(|_| windows::core::Error::from(E_POINTER))?
    }

    fn create_controller(
        hwnd: HWND,
        env: &ICoreWebView2Environment,
    ) -> windows::core::Result<ICoreWebView2Controller> {
        let (tx, rx) = mpsc::channel();
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |_err, ctl: Option<ICoreWebView2Controller>| {
                let result = ctl.ok_or_else(|| windows::core::Error::from(E_POINTER));
                let _ = tx.send(result);
                Ok(())
            },
        ));
        unsafe {
            env.CreateCoreWebView2Controller(hwnd, &handler)?;
        }
        wait_with_pump(rx).map_err(|_| windows::core::Error::from(E_POINTER))?
    }
}

#[cfg(not(target_os = "windows"))]
pub mod chromium {
    //! Non-Windows build of the embed.
    //!
    //! There is no host WebView here — the native platform uses `nilweb` for
    //! real pages — so this module is the *contract* the shell is written
    //! against, backed by an in-memory model. That keeps `cargo test
    //! --workspace` on Linux honest about navigation semantics (history,
    //! back/forward, loading state) instead of compiling a pile of no-ops.

    use std::sync::{Arc, Mutex};

    /// Same shape as the Windows implementation, one contract on every target.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct NavState {
        pub url: String,
        pub title: String,
        pub is_loading: bool,
        pub can_back: bool,
        pub can_forward: bool,
        pub last_error: Option<String>,
        pub revision: u64,
    }

    #[derive(Default)]
    struct Stub {
        nav: NavState,
        history: Vec<String>,
        index: usize,
        user_agent: Option<String>,
    }

    pub struct NilBrowser {
        pub is_visible: bool,
        stub: Arc<Mutex<Stub>>,
    }

    fn opened(url: &str) -> NilBrowser {
        let browser = NilBrowser {
            is_visible: true,
            stub: Arc::new(Mutex::new(Stub::default())),
        };
        if !url.is_empty() && !url.starts_with("html:") {
            let _ = navigate_to(&browser, url);
        }
        browser
    }

    pub fn create_embedded_browser(
        _parent_hwnd: isize,
        _x: i32,
        _y: i32,
        _w: i32,
        _h: i32,
        url: &str,
    ) -> Result<NilBrowser, String> {
        Ok(opened(url))
    }

    pub fn create_isolated_webview(
        _parent_hwnd: isize,
        _user_data_dir: &std::path::Path,
        _x: i32,
        _y: i32,
        _w: i32,
        _h: i32,
        url: &str,
    ) -> Result<NilBrowser, String> {
        Ok(opened(url))
    }

    pub fn set_bounds(
        _browser: &NilBrowser,
        _x: i32,
        _y: i32,
        _w: i32,
        _h: i32,
    ) -> Result<(), String> {
        Ok(())
    }

    pub fn set_visible(browser: &mut NilBrowser, visible: bool) -> Result<(), String> {
        browser.is_visible = visible;
        Ok(())
    }

    pub fn navigate_to(browser: &NilBrowser, url: &str) -> Result<(), String> {
        let mut s = browser.stub.lock().map_err(|_| "stub poisoned".to_string())?;
        s.history.truncate(s.index + 1);
        s.history.push(url.to_string());
        s.index = s.history.len().saturating_sub(1);
        let can_back = s.index > 0;
        let nav = &mut s.nav;
        nav.url = url.to_string();
        nav.title = url.to_string();
        nav.is_loading = false;
        nav.last_error = None;
        nav.can_back = can_back;
        nav.can_forward = false;
        nav.revision = nav.revision.wrapping_add(1);
        Ok(())
    }

    pub fn reload(browser: &NilBrowser) -> Result<(), String> {
        if let Ok(mut s) = browser.stub.lock() {
            s.nav.is_loading = false;
            s.nav.last_error = None;
            s.nav.revision = s.nav.revision.wrapping_add(1);
        }
        Ok(())
    }

    fn move_in_history(browser: &NilBrowser, delta: isize) -> bool {
        let Ok(mut s) = browser.stub.lock() else {
            return false;
        };
        let target = s.index as isize + delta;
        if target < 0 || target as usize >= s.history.len() {
            return false;
        }
        s.index = target as usize;
        let url = s.history[s.index].clone();
        let can_back = s.index > 0;
        let can_forward = s.index + 1 < s.history.len();
        let nav = &mut s.nav;
        nav.url = url.clone();
        nav.title = url;
        nav.is_loading = false;
        nav.last_error = None;
        nav.can_back = can_back;
        nav.can_forward = can_forward;
        nav.revision = nav.revision.wrapping_add(1);
        true
    }

    /// Returns whether the engine actually moved.
    pub fn back(browser: &NilBrowser) -> bool {
        move_in_history(browser, -1)
    }

    pub fn forward(browser: &NilBrowser) -> bool {
        move_in_history(browser, 1)
    }

    pub fn can_go_back(browser: &NilBrowser) -> bool {
        browser
            .stub
            .lock()
            .map(|s| s.nav.can_back)
            .unwrap_or(false)
    }

    pub fn can_go_forward(browser: &NilBrowser) -> bool {
        browser
            .stub
            .lock()
            .map(|s| s.nav.can_forward)
            .unwrap_or(false)
    }

    pub fn nav_state(browser: &NilBrowser) -> NavState {
        browser
            .stub
            .lock()
            .map(|s| s.nav.clone())
            .unwrap_or_default()
    }

    pub fn set_user_agent(browser: &NilBrowser, ua: &str) -> Result<(), String> {
        if let Ok(mut s) = browser.stub.lock() {
            s.user_agent = Some(ua.to_string());
        }
        Ok(())
    }

    pub fn set_zoom(_browser: &NilBrowser, _factor: f64) -> Result<(), String> {
        Ok(())
    }

    pub fn eval_js(_browser: &NilBrowser, _script: &str) -> Result<(), String> {
        Ok(())
    }

    pub fn get_document_title(browser: &NilBrowser) -> Option<String> {
        let title = browser.stub.lock().ok()?.nav.title.clone();
        if title.is_empty() {
            None
        } else {
            Some(title)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A page opened at start must record its URL and expose no history.
        #[test]
        fn opening_a_page_sets_the_navigation_state() {
            let b = opened("https://example.com/");
            let nav = nav_state(&b);
            assert_eq!(nav.url, "https://example.com/");
            assert!(!nav.is_loading);
            assert!(!nav.can_back);
            assert!(!nav.can_forward);
        }

        /// Back/forward must actually move through the visited list and say so.
        #[test]
        fn back_and_forward_walk_real_history() {
            let b = opened("https://a.example/");
            navigate_to(&b, "https://b.example/").unwrap();
            navigate_to(&b, "https://c.example/").unwrap();

            assert!(nav_state(&b).can_back);
            assert!(!nav_state(&b).can_forward);

            assert!(back(&b));
            assert_eq!(nav_state(&b).url, "https://b.example/");
            assert!(nav_state(&b).can_forward);

            assert!(back(&b));
            assert_eq!(nav_state(&b).url, "https://a.example/");
            // At the start of history there is nowhere left to go.
            assert!(!back(&b));

            assert!(forward(&b));
            assert_eq!(nav_state(&b).url, "https://b.example/");
        }

        /// Navigating from the middle of history drops the forward branch,
        /// exactly like a browser.
        #[test]
        fn navigating_after_back_drops_the_forward_entries() {
            let b = opened("https://a.example/");
            navigate_to(&b, "https://b.example/").unwrap();
            assert!(back(&b));
            navigate_to(&b, "https://d.example/").unwrap();
            assert!(!nav_state(&b).can_forward);
            assert_eq!(nav_state(&b).url, "https://d.example/");
        }
    }
}

