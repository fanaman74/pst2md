use std::path::PathBuf;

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
        || target.starts_with("mailto:"))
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

#[cfg(windows)]
struct ComGuard(bool);

#[cfg(windows)]
impl ComGuard {
    fn init() -> Result<Self> {
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
        };
        let hr = unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
        };
        if hr.is_ok() {
            Ok(Self(true))
        } else if hr == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            // COM is already initialized on this thread in another apartment model.
            Ok(Self(false))
        } else {
            Err(anyhow::anyhow!("COM initialization failed: {hr:?}"))
        }
    }
}

#[cfg(windows)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

/// Open a native Windows file picker filtered to `.pst` and `.ost` archives.
#[cfg(windows)]
pub fn pick_archive_file() -> Result<Option<PathBuf>> {
    use windows::Win32::Foundation::ERROR_CANCELLED;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FileOpenDialog, IFileOpenDialog,
        SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    let _com = ComGuard::init()?;
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .context("could not open the Windows file picker")?;

    let title = wide("Choose an Outlook archive");
    let filter_name = wide("Outlook Archives (*.pst;*.ost)");
    let filter_spec = wide("*.pst;*.ost");
    let specs = [COMDLG_FILTERSPEC {
        pszName: PCWSTR(filter_name.as_ptr()),
        pszSpec: PCWSTR(filter_spec.as_ptr()),
    }];

    unsafe {
        let mut options = dialog.GetOptions()?;
        options |= FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR;
        dialog.SetOptions(options)?;
        dialog.SetTitle(PCWSTR(title.as_ptr()))?;
        dialog.SetFileTypes(&specs)?;
        dialog.SetFileTypeIndex(1)?;
        match dialog.Show(None) {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(err) => return Err(err.into()),
        }
        let item = dialog.GetResult()?;
        let ptr = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path_str = ptr.to_string().unwrap_or_default();
        CoTaskMemFree(Some(ptr.0 as *const std::ffi::c_void));
        if path_str.is_empty() {
            Ok(None)
        } else {
            Ok(Some(PathBuf::from(path_str)))
        }
    }
}

/// Open a native Windows folder picker dialog.
#[cfg(windows)]
pub fn pick_folder(title: &str) -> Result<Option<PathBuf>> {
    use windows::Win32::Foundation::ERROR_CANCELLED;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
        SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    let _com = ComGuard::init()?;
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .context("could not open the Windows folder picker")?;

    let title_wide = wide(title);
    unsafe {
        let mut options = dialog.GetOptions()?;
        options |= FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR;
        dialog.SetOptions(options)?;
        dialog.SetTitle(PCWSTR(title_wide.as_ptr()))?;
        match dialog.Show(None) {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(err) => return Err(err.into()),
        }
        let item = dialog.GetResult()?;
        let ptr = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path_str = ptr.to_string().unwrap_or_default();
        CoTaskMemFree(Some(ptr.0 as *const std::ffi::c_void));
        if path_str.is_empty() {
            Ok(None)
        } else {
            Ok(Some(PathBuf::from(path_str)))
        }
    }
}

/// Minimal native Win32 progress window shown during startup database/storage
/// relocation so multi-gigabyte copies give immediate feedback before WebView2
/// launches.
#[cfg(windows)]
pub struct ProgressWindow {
    hwnd: windows_sys::Win32::Foundation::HWND,
    label: windows_sys::Win32::Foundation::HWND,
    bar: windows_sys::Win32::Foundation::HWND,
    font: windows_sys::Win32::Graphics::Gdi::HFONT,
}

#[cfg(windows)]
impl ProgressWindow {
    pub fn show(title: &str, message: &str) -> Option<Self> {
        use std::ptr;
        use windows_sys::Win32::Graphics::Gdi::{
            COLOR_WINDOW, CreateFontW, FW_NORMAL, GetStockObject, HBRUSH,
        };
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::Controls::{
            ICC_PROGRESS_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx, PBM_SETRANGE32,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, GetSystemMetrics, RegisterClassW, SM_CXSCREEN,
            SM_CYSCREEN, SW_SHOW, SendMessageW, ShowWindow, WM_SETFONT, WNDCLASSW, WS_CAPTION,
            WS_CHILD, WS_EX_TOPMOST, WS_VISIBLE,
        };

        unsafe {
            let icc = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_PROGRESS_CLASS,
            };
            InitCommonControlsEx(&icc);

            let hinstance = GetModuleHandleW(ptr::null());
            let class_name = wide("Pst2mdProgressWindow");
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(DefWindowProcW),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: ptr::null_mut(),
                hCursor: ptr::null_mut(),
                hbrBackground: (COLOR_WINDOW + 1) as usize as HBRUSH,
                lpszMenuName: ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);

            let width = 460;
            let height = 148;
            let x = (GetSystemMetrics(SM_CXSCREEN) - width) / 2;
            let y = (GetSystemMetrics(SM_CYSCREEN) - height) / 2;
            let title_w = wide(title);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                class_name.as_ptr(),
                title_w.as_ptr(),
                WS_CAPTION | WS_VISIBLE,
                x.max(0),
                y.max(0),
                width,
                height,
                ptr::null_mut(),
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            );
            if hwnd.is_null() {
                return None;
            }

            let font_name = wide("Segoe UI");
            let font = CreateFontW(
                -14,
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                font_name.as_ptr(),
            );
            let font_handle = if font.is_null() {
                GetStockObject(17) // DEFAULT_GUI_FONT
            } else {
                font
            };

            let static_class = wide("STATIC");
            let message_w = wide(message);
            let label = CreateWindowExW(
                0,
                static_class.as_ptr(),
                message_w.as_ptr(),
                WS_CHILD | WS_VISIBLE,
                20,
                18,
                width - 56,
                44,
                hwnd,
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            );
            if !label.is_null() && !font_handle.is_null() {
                SendMessageW(label, WM_SETFONT, font_handle as usize, 1);
            }

            let progress_class = wide("msctls_progress32");
            let bar = CreateWindowExW(
                0,
                progress_class.as_ptr(),
                ptr::null(),
                WS_CHILD | WS_VISIBLE,
                20,
                72,
                width - 56,
                20,
                hwnd,
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            );
            if !bar.is_null() {
                SendMessageW(bar, PBM_SETRANGE32, 0, 100);
            }

            ShowWindow(hwnd, SW_SHOW);
            let window = Self {
                hwnd,
                label,
                bar,
                font,
            };
            window.pump();
            Some(window)
        }
    }

    pub fn update(&self, message: &str, percent: u32) {
        use windows_sys::Win32::UI::Controls::PBM_SETPOS;
        use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, SetWindowTextW};
        unsafe {
            if !self.label.is_null() {
                let text = wide(message);
                SetWindowTextW(self.label, text.as_ptr());
            }
            if !self.bar.is_null() {
                SendMessageW(self.bar, PBM_SETPOS, percent.min(100) as usize, 0);
            }
        }
        self.pump();
    }

    pub fn pump(&self) {
        use std::ptr;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

#[cfg(windows)]
impl Drop for ProgressWindow {
    fn drop(&mut self) {
        unsafe {
            if !self.hwnd.is_null() {
                windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(self.hwnd);
            }
            if !self.font.is_null() {
                windows_sys::Win32::Graphics::Gdi::DeleteObject(self.font);
            }
        }
    }
}
