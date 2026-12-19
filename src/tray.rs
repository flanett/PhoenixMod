use crate::plugins::PluginState;
use crate::setup;
use crate::webui::UI_PORT;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostQuitMessage, TranslateMessage, MSG,
};

fn build_tray_icon() -> Icon {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = (y * SIZE + x) * 4;
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= 14.5 {
                let is_center = dist <= 5.2;
                let is_ring = dist >= 11.2 && dist <= 13.5;
                if is_center {
                    rgba[idx..idx + 4].copy_from_slice(&[255, 255, 255, 255]);
                } else if is_ring {
                    rgba[idx..idx + 4].copy_from_slice(&[114, 137, 218, 255]);
                } else {
                    rgba[idx..idx + 4].copy_from_slice(&[88, 101, 242, 255]);
                }
            } else {
                rgba[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    Icon::from_rgba(rgba, SIZE as u32, SIZE as u32).expect("valid tray icon RGBA")
}

fn open_file_default(path: &PathBuf) {
    if !path.exists() {
        let _ = std::fs::write(path, "");
    }
    let _ = Command::new("cmd")
        .creation_flags(setup::CREATE_NO_WINDOW)
        .args(["/C", "start", "", &path.to_string_lossy()])
        .spawn();
}

/// Runs the native Win32 tray icon + message loop on the main thread.
/// Left-clicking the tray icon opens the Discord-dark GUI window.
pub fn run_tray(state: Arc<PluginState>, config_path: PathBuf) {
    unsafe {
        let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
    }

    let item_gui = MenuItem::new("Открыть настройки (GUI)", true, None);
    let item_restart_dc = MenuItem::new("Перезапустить Discord", true, None);
    let item_open_log = MenuItem::new("Открыть лог удалённых", true, None);
    let item_open_rel = MenuItem::new("Открыть лог друзей/серверов", true, None);
    let item_open_cfg = MenuItem::new("Открыть config.toml", true, None);
    let item_uninstall = MenuItem::new("Полный откат и выход", true, None);
    let item_quit = MenuItem::new("Выход", true, None);

    let menu = Menu::new();
    let _ = menu.append_items(&[
        &item_gui,
        &item_restart_dc,
        &PredefinedMenuItem::separator(),
        &item_open_log,
        &item_open_rel,
        &item_open_cfg,
        &PredefinedMenuItem::separator(),
        &item_uninstall,
        &item_quit,
    ]);

    let _tray = match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("PhoenixMod — ЛКМ: настройки")
        .with_icon(build_tray_icon())
        .build()
    {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!("Tray icon unavailable (running headless): {}", e);
            None
        }
    };

    if _tray.is_none() {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }

    let id_gui = item_gui.id().clone();
    let id_restart_dc = item_restart_dc.id().clone();
    let id_open_log = item_open_log.id().clone();
    let id_open_rel = item_open_rel.id().clone();
    let id_open_cfg = item_open_cfg.id().clone();
    let id_uninstall = item_uninstall.id().clone();
    let id_quit = item_quit.id().clone();

    let menu_rx = MenuEvent::receiver();
    let tray_rx = TrayIconEvent::receiver();

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);

            while let Ok(ev) = tray_rx.try_recv() {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = ev
                {
                    setup::open_settings_gui(UI_PORT);
                }
            }

            while let Ok(event) = menu_rx.try_recv() {
                let id = event.id();
                if id == &id_gui {
                    setup::open_settings_gui(UI_PORT);
                } else if id == &id_restart_dc {
                    std::thread::spawn(|| setup::launch_or_restart_discord(true));
                } else if id == &id_open_log {
                    let log_file = PathBuf::from(&state.cfg().message_logger.log_file);
                    open_file_default(&log_file);
                } else if id == &id_open_rel {
                    open_file_default(&PathBuf::from("relationships.jsonl"));
                } else if id == &id_open_cfg {
                    open_file_default(&config_path);
                } else if id == &id_uninstall {
                    setup::full_uninstall();
                    PostQuitMessage(0);
                    std::process::exit(0);
                } else if id == &id_quit {
                    setup::deactivate_routing();
                    PostQuitMessage(0);
                    std::process::exit(0);
                }
            }
        }
    }
}
