use anyhow::{Context, Result};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::window::{Icon, Theme, WindowBuilder};
use wry::{NewWindowResponse, WebContext, WebViewBuilder, WebViewBuilderExtWindows};

use crate::config::Settings;

const WINDOW_ICON: &[u8] = include_bytes!("../assets/pst2md-icon.rgba");
const WINDOW_ICON_SIZE: u32 = 128;

/// Open the native pst2md window. The embedded HTTP service is already
/// listening on `url`; the window itself is WebView2-backed and has no browser
/// chrome, address bar, tabs, or external navigation.
pub fn run_window(url: String, settings: &Settings) -> Result<()> {
    let event_loop = EventLoop::new();
    let icon = Icon::from_rgba(WINDOW_ICON.to_vec(), WINDOW_ICON_SIZE, WINDOW_ICON_SIZE).ok();
    let window = WindowBuilder::new()
        .with_title("pst2md — A private archive")
        .with_inner_size(LogicalSize::new(1460.0, 930.0))
        .with_min_inner_size(LogicalSize::new(1020.0, 680.0))
        .with_theme(Some(Theme::Light))
        .with_window_icon(icon)
        .build(&event_loop)
        .context("Could not create the pst2md window")?;

    let webview_data = settings.webview_dir();
    std::fs::create_dir_all(&webview_data)
        .with_context(|| format!("Could not create {}", webview_data.display()))?;
    let mut web_context = WebContext::new(Some(webview_data));
    let local_origin = url.trim_end_matches('/').to_string();
    let navigation_origin = local_origin.clone();
    let builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(url)
        .with_background_color((242, 238, 228, 255))
        .with_devtools(cfg!(debug_assertions))
        .with_browser_accelerator_keys(false)
        .with_default_context_menus(cfg!(debug_assertions))
        .with_initialization_script(
            "window.__PST2MD_DESKTOP__ = true;\n\
             document.addEventListener('DOMContentLoaded', () => document.documentElement.classList.add('is-desktop-shell'));",
        )
        .with_navigation_handler(move |target| {
            if is_internal_url(&target, &navigation_origin) {
                true
            } else {
                open_external(&target);
                false
            }
        })
        .with_new_window_req_handler(|target, _features| {
            open_external(&target);
            NewWindowResponse::Deny
        });
    let webview = builder
        .build(&window)
        .map_err(|error| anyhow::anyhow!("Could not start the embedded WebView2 UI: {error}"))?;

    let mut event_loop = event_loop;
    event_loop.run_return(|event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
        }
    });

    drop(webview);
    drop(web_context);
    drop(window);
    Ok(())
}

fn is_internal_url(target: &str, local_origin: &str) -> bool {
    if target == local_origin || target == "about:blank" {
        return true;
    }
    if let Some(rest) = target.strip_prefix(local_origin) {
        return rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#');
    }
    false
}

fn open_external(target: &str) {
    if !(target.starts_with("https://")
        || target.starts_with("http://")
        || target.starts_with("mailto:")
        || target.starts_with("file://"))
    {
        return;
    }
    let _ = shell_open(target);
}

#[cfg(windows)]
fn shell_open(target: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let operation = wide("open");
    let file = wide(target);
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    result as isize > 32
}

pub fn show_error_dialog(title: &str, message: &str) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let title = wide(title);
        let message = wide(message);
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("{title}: {message}");
    }
}

#[cfg(windows)]
fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}
