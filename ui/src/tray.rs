// SPDX-License-Identifier: GPL-3.0-only
#![windows_subsystem = "windows"]
mod platform;

use platform::{spawn, wide};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Input::KeyboardAndMouse::GetAsyncKeyState, Shell::*, WindowsAndMessaging::*},
};
const CALLBACK: u32 = WM_APP + 1;

fn open() {
    if !platform::focus() {
        let _ = spawn("astraclash.exe", &[]);
    }
}
use daemon::{
    desktop,
    language::{russian, tr},
};
use slint::{
    ComponentHandle,
    winit_030::{
        WinitWindowAccessor,
        winit::{
            platform::windows::WindowAttributesExtWindows,
            raw_window_handle::{HasWindowHandle, RawWindowHandle},
        },
    },
};
use std::{cell::RefCell, time::Duration};
slint::slint! { #[edition = "1.19"] export { TrayPanel } from "tray.slint"; }

thread_local! {
    static MENU:RefCell<Option<TrayPanel>>=const{RefCell::new(None)};
    static GENERATION:std::cell::Cell<u64>=const{std::cell::Cell::new(0)};
    static DISMISS:slint::Timer=slint::Timer::default();
}
fn pref(file: &str) -> String {
    daemon::data_root()
        .ok()
        .and_then(|path| std::fs::read_to_string(path.join(file)).ok())
        .unwrap_or_default()
}
fn run_action(op: String, value: String) {
    if op == "open" {
        open();
        return;
    }
    std::thread::spawn(move || {
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|rt| {
                rt.block_on(async {
                    if op == "connect" {
                        platform::connect_proxy().await
                    } else {
                        desktop::command(&op, &value, "").await
                    }
                })
            });
        if result.is_err() {
            unsafe {
                MessageBoxW(
                    null_mut(),
                    wide(tr(
                        "Command failed. Check your profile and service status in Settings.",
                        "Команда не выполнена. Проверьте конфиг и состояние службы в настройках.",
                    ))
                    .as_ptr(),
                    wide("AstraClash").as_ptr(),
                    MB_ICONWARNING,
                );
            }
        }
    });
}

fn configure(panel: &TrayPanel, s: Option<desktop::Snapshot>) {
    let mut power = ("open", "");
    let mut label = tr("Checking…", "Проверка…");
    panel.set_checked(s.is_some());
    panel.set_available(false);
    panel.set_connected(false);
    panel.set_ready(false);
    panel.set_profile("AstraClash".into());
    panel.set_status(tr("Core unavailable", "Нет связи с ядром").into());
    if let Some(s) = s {
        let tun = pref("connection") == "tun";
        let connected = s.tun || s.proxy == "on";
        panel.set_connected(connected);
        panel.set_ready(s.ready);
        panel.set_available(true);
        if s.active != "direct" {
            panel.set_profile(s.active.as_str().into());
        }
        panel.set_status(
            if s.starting {
                tr("Starting core…", "Запуск ядра…")
            } else if s.tun && !s.ready {
                tr("Waiting for TUN core", "Ожидание ядра TUN")
            } else if s.tun {
                tr("TUN  ·  Connected", "TUN  ·  Подключено")
            } else if connected {
                tr("System proxy", "Системный прокси")
            } else if s.ready {
                tr("Core running", "Ядро запущено")
            } else {
                tr("Disconnected", "Отключено")
            }
            .into(),
        );
        (power, label) = if s.tun {
            (("tun", "off"), tr("Disconnect TUN", "Отключить TUN"))
        } else if connected {
            (("proxy", "off"), tr("Disconnect proxy", "Отключить прокси"))
        } else if s.active == "direct" {
            (("open", ""), tr("Choose profile", "Выбрать конфиг"))
        } else if s.proxy != "off" {
            panel.set_available(false);
            (
                ("open", ""),
                tr("Another proxy is on", "Другой прокси активен"),
            )
        } else if tun && !s.service {
            (("open", ""), tr("Set up TUN", "Настроить TUN"))
        } else if tun {
            (("tun", "on"), tr("Connect TUN", "Подключить TUN"))
        } else {
            (("connect", ""), tr("Connect proxy", "Подключить прокси"))
        };
    }
    panel.set_power(label.into());
    let weak = panel.as_weak();
    panel.on_action(move |id| {
        if let Some(menu) = weak.upgrade() {
            let _ = menu.hide();
        }
        let (op, value) = match id.as_str() {
            "quit" => ("shutdown", ""),
            "power" => power,
            _ => (id.as_str(), ""),
        };
        run_action(op.into(), value.into());
    });
}

fn prepare_panel() -> Result<TrayPanel, slint::PlatformError> {
    let panel = TrayPanel::new()?;
    configure(&panel, None);
    panel.set_status(tr("Checking…", "Проверка…").into());
    style_popup(&panel);
    MENU.with(|m| {
        m.replace(Some(panel.clone_strong()));
    });
    Ok(panel)
}

fn style_popup(panel: &TrayPanel) -> Option<HWND> {
    panel
        .window()
        .with_winit_window(|window| {
            let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
                return None;
            };
            let hwnd = handle.hwnd.get() as HWND;
            // The popup has an invisible native owner even before its first show.
            unsafe {
                let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                let wanted = (style | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW;
                if wanted != style {
                    SetWindowLongW(hwnd, GWL_EXSTYLE, wanted as i32);
                }
            }
            Some(hwnd)
        })
        .flatten()
}

fn popup(pos: POINT) {
    let cached = MENU.with(|m| m.borrow().as_ref().map(ComponentHandle::clone_strong));
    let Some(panel) = cached.or_else(|| prepare_panel().ok()) else {
        open();
        return;
    };
    if panel.window().is_visible() {
        let _ = panel.hide();
        return;
    }
    let token = GENERATION.with(|g| {
        g.set(g.get().wrapping_add(1));
        g.get()
    });
    daemon::language::load();
    if panel.get_russian() != russian() {
        panel.set_russian(russian());
        configure(&panel, None);
        panel.set_status(tr("Checking…", "Проверка…").into());
    }
    panel.set_dark(match pref("theme").trim() {
        "light" => false,
        "dark" => true,
        _ => desktop::dark_preference(),
    });
    panel.set_motion(!pref("feedback").contains("static"));
    unsafe {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(MonitorFromPoint(pos, MONITOR_DEFAULTTONEAREST), &mut info) == 0 {
            return;
        }
        let work = info.rcWork;
        let size = slint::LogicalSize::new(298., 294.).to_physical(panel.window().scale_factor());
        let x = (pos.x - size.width as i32 / 2)
            .min(work.right - size.width as i32 - 8)
            .max(work.left + 8);
        let y = (pos.y - size.height as i32 - 8)
            .min(work.bottom - size.height as i32 - 8)
            .max(work.top + 8);
        panel
            .window()
            .set_position(slint::PhysicalPosition::new(x, y));
        if panel.show().is_err() {
            return;
        }
        let native = style_popup(&panel);
        if let Some(hwnd) = native {
            SetForegroundWindow(hwnd);
        }
        let mut focused = false;
        let mut frames = 0;
        let weak = panel.as_weak();
        DISMISS.with(|timer| {
            timer.start(
                slint::TimerMode::Repeated,
                Duration::from_millis(45),
                move || {
                    let hwnd = native
                        .or_else(|| weak.upgrade().and_then(|p| style_popup(&p)))
                        .unwrap_or(null_mut());
                    if let Some(p) = weak.upgrade()
                        && p.window().is_visible()
                        && GetAsyncKeyState(27) >= 0
                    {
                        frames += 1;
                        if !focused && frames <= 3 && !hwnd.is_null() {
                            SetForegroundWindow(hwnd);
                        }
                        let active = !hwnd.is_null() && GetForegroundWindow() == hwnd;

                        if active {
                            focused = true;
                            return;
                        }
                        if !focused {
                            // Windows may keep the taskbar in front until the next click.
                            let mut cursor = POINT::default();
                            GetCursorPos(&mut cursor);
                            let origin = p.window().position();
                            let size = p.window().size();
                            let inside = ((cursor.x - origin.x) as u32) < size.width
                                && ((cursor.y - origin.y) as u32) < size.height;
                            if frames < 4
                                || inside
                                || (GetAsyncKeyState(1) >= 0 && GetAsyncKeyState(2) >= 0)
                            {
                                return;
                            }
                        }
                    }
                    if let Some(p) = weak.upgrade() {
                        let _ = p.hide();
                    }
                    DISMISS.with(|t| t.stop());
                },
            )
        });
    }
    let weak = panel.as_weak();

    std::thread::spawn(move || {
        let snapshot = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()
            .and_then(|rt| rt.block_on(desktop::poll()).ok());
        let _ = weak.upgrade_in_event_loop(move |p| {
            if GENERATION.with(|g| g.get()) == token {
                configure(&p, snapshot);
            }
        });
    });
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg == CALLBACK {
            match l as u32 {
                WM_LBUTTONUP => open(),
                WM_RBUTTONUP => {
                    let mut pos = POINT::default();
                    GetCursorPos(&mut pos);
                    SetForegroundWindow(hwnd);
                    let _ = slint::invoke_from_event_loop(move || popup(pos));
                }
                _ => {}
            }
            return 0;
        }
        if msg == WM_DESTROY {
            PostQuitMessage(0);
            return 0;
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
fn main() -> anyhow::Result<()> {
    if !platform::unique("AstraClash.Tray") {
        return Ok(());
    }
    let class = wide("STATIC");
    // A hidden owner keeps the popup off the taskbar from the first frame.
    let owner = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        )
    } as isize;
    anyhow::ensure!(owner != 0, "tray owner");
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(move |attrs| {
            attrs.with_owner_window(owner).with_skip_taskbar(true)
        })
        .select()?;
    let worker = std::thread::spawn(|| {
        let result = listen();
        let _ = slint::quit_event_loop();
        result
    });
    slint::invoke_from_event_loop(|| {
        let _ = prepare_panel();
    })?;
    slint::run_event_loop_until_quit()?;
    worker.join().map_err(|_| anyhow::anyhow!("tray failed"))?
}

fn listen() -> anyhow::Result<()> {
    let login = std::env::args().nth(1);
    let autostart = matches!(login.as_deref(), Some("--login" | "--connect"));
    let connect = login.as_deref() == Some("--connect");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let class = wide("AstraClashTray");
    // SAFETY: the class name and icon data live through the message loop.
    unsafe {
        let instance = GetModuleHandleW(null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        anyhow::ensure!(RegisterClassW(&wc) != 0, "tray class");
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        anyhow::ensure!(!hwnd.is_null(), "tray window");
        let handle = hwnd as usize;
        std::thread::spawn(move || {
            // Keep supervision independent of the desktop window and its event loop.
            let result = rt.block_on(daemon::supervise_tray(autostart, connect));
            if result.is_err() && rt.block_on(daemon::desktop::poll()).is_ok() {
                // Standalone daemon already owns the pipe.
                while rt.block_on(daemon::desktop::poll()).is_ok() {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                }
            }
            if result.is_ok() {
                use windows_sys::Win32::{
                    Foundation::CloseHandle,
                    System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent},
                };
                let event = OpenEventW(
                    EVENT_MODIFY_STATE,
                    0,
                    wide("Local\\AstraClash.QuitUI").as_ptr(),
                );
                if !event.is_null() {
                    SetEvent(event);
                    CloseHandle(event);
                }
            }
            PostMessageW(handle as HWND, WM_CLOSE, 0, 0);
        });
        let icon = LoadImageW(
            instance,
            101usize as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        );
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
            uCallbackMessage: CALLBACK,
            hIcon: icon,
            ..Default::default()
        };
        let title = wide("AstraClash");
        data.szTip[..title.len()].copy_from_slice(&title);
        Shell_NotifyIconW(NIM_ADD, &data);
        let recreated = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.message == recreated {
                Shell_NotifyIconW(NIM_ADD, &data);
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Shell_NotifyIconW(NIM_DELETE, &data);
        DestroyIcon(icon);
    }
    Ok(())
}
