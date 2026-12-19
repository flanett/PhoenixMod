use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

static RESTARTING_DISCORD: AtomicBool = AtomicBool::new(false);

pub fn is_restarting_discord() -> bool {
    RESTARTING_DISCORD.load(Ordering::Relaxed)
}

type Hkey = isize;
const HKEY_CURRENT_USER: Hkey = 0x8000_0001u32 as i32 as isize;
const KEY_QUERY_VALUE: u32 = 0x0001;
const KEY_SET_VALUE: u32 = 0x0002;
const REG_SZ: u32 = 1;

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        hkey: Hkey,
        lp_sub_key: *const u16,
        ul_options: u32,
        sam_desired: u32,
        phk_result: *mut Hkey,
    ) -> i32;
    fn RegQueryValueExW(
        hkey: Hkey,
        lp_value_name: *const u16,
        lp_reserved: *mut u32,
        lp_type: *mut u32,
        lp_data: *mut u8,
        lpcb_data: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        hkey: Hkey,
        lp_value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        lp_data: *const u8,
        cb_data: u32,
    ) -> i32;
    fn RegCloseKey(hkey: Hkey) -> i32;
}

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read_proxy_override(hkey: Hkey) -> String {
    let val_name = to_wide("ProxyOverride");
    unsafe {
        let mut reg_type: u32 = 0;
        let mut byte_len: u32 = 0;
        if RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            std::ptr::null_mut(),
            &mut reg_type,
            std::ptr::null_mut(),
            &mut byte_len,
        ) == 0
            && byte_len >= 2
        {
            let mut buf = vec![0u16; (byte_len as usize + 1) / 2];
            if RegQueryValueExW(
                hkey,
                val_name.as_ptr(),
                std::ptr::null_mut(),
                &mut reg_type,
                buf.as_mut_ptr() as *mut u8,
                &mut byte_len,
            ) == 0
            {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                return String::from_utf16_lossy(&buf[..end]);
            }
        }
    }
    String::new()
}

fn write_proxy_override(hkey: Hkey, new_val: &str) {
    let val_name = to_wide("ProxyOverride");
    let wide = to_wide(new_val);
    unsafe {
        let _ = RegSetValueExW(
            hkey,
            val_name.as_ptr(),
            0,
            REG_SZ,
            wide.as_ptr() as *const u8,
            (wide.len() * 2) as u32,
        );
    }
}

/// Pure-Rust Win32 registry check/repair for WinINET `ProxyOverride`.
/// Zero subprocesses, <1ms. Safe to call on every startup and periodically (VPN apps often overwrite ProxyOverride).
pub fn ensure_proxy_override() {
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    unsafe {
        let mut hkey: Hkey = 0;
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            &mut hkey,
        ) != 0
        {
            return;
        }

        let current = read_proxy_override(hkey);
        let mut items: Vec<String> = if current.trim().is_empty() {
            vec!["localhost".into(), "127.*".into(), "<local>".into()]
        } else {
            current
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        };

        let mut changed = false;
        for dom in ["discord.com", "gateway.discord.gg"] {
            if !items.iter().any(|x| x.eq_ignore_ascii_case(dom)) {
                items.push(dom.to_string());
                changed = true;
            }
        }

        if changed {
            write_proxy_override(hkey, &items.join(";"));
        }

        RegCloseKey(hkey);
    }
}

/// Pure-Rust Win32 removal of `discord.com` and `gateway.discord.gg` from WinINET `ProxyOverride`.
pub fn remove_proxy_override() {
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    unsafe {
        let mut hkey: Hkey = 0;
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            &mut hkey,
        ) != 0
        {
            return;
        }

        let current = read_proxy_override(hkey);
        if !current.trim().is_empty() {
            let items: Vec<&str> = current
                .split(';')
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && !s.eq_ignore_ascii_case("discord.com")
                        && !s.eq_ignore_ascii_case("gateway.discord.gg")
                })
                .collect();
            let new_val = items.join(";");
            if new_val != current {
                write_proxy_override(hkey, &new_val);
            }
        }

        RegCloseKey(hkey);
    }
}

/// Ensure Discord's root launcher (`%LOCALAPPDATA%\Discord\Discord.exe`) selects Phoenix instead of Electron
/// after a prior `boot_fallback` handoff.
pub fn ensure_phoenix_default_launcher() {
    if find_phoenix_exe().is_none() {
        return;
    }
    let Some(local_app) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let discord_dir = PathBuf::from(&local_app).join("Discord");
    let launcher_cfg = discord_dir.join("launcher_settings.toml");
    if let Ok(raw) = std::fs::read_to_string(&launcher_cfg) {
        if !raw.contains(r#"distribution = "phoenix""#) {
            let _ = std::fs::write(&launcher_cfg, "distribution = \"phoenix\"\n");
        }
    } else if discord_dir.exists() {
        let _ = std::fs::write(&launcher_cfg, "distribution = \"phoenix\"\n");
    }

    let handoff = discord_dir.join("install-state").join("handoff.toml");
    if handoff.exists() {
        let _ = std::fs::remove_file(handoff);
    }

    let boot_state = PathBuf::from(&local_app)
        .join("Discord-PhoenixData")
        .join("boot-state");
    if boot_state.exists() {
        let _ = std::fs::remove_file(boot_state);
    }
}

fn hidden_ps(script: &str) -> std::io::Result<std::process::ExitStatus> {
    Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", script])
        .status()
}

fn flush_dns() {
    let _ = Command::new("ipconfig")
        .creation_flags(CREATE_NO_WINDOW)
        .arg("/flushdns")
        .status();
}

fn hosts_file_path() -> PathBuf {
    PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()))
        .join(r"System32\drivers\etc\hosts")
}

/// Check if Discord Phoenix is installed and return path to latest `phoenix-*\Discord.exe`.
pub fn find_phoenix_exe() -> Option<PathBuf> {
    let local_app = std::env::var_os("LOCALAPPDATA")?;
    let discord_dir = PathBuf::from(local_app).join("Discord");
    let entries = std::fs::read_dir(&discord_dir).ok()?;
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with("phoenix-") {
            let exe = entry.path().join("Discord.exe");
            if exe.exists() {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                candidates.push((mtime, exe));
            }
        }
    }
    candidates.sort_by_key(|(t, _)| *t);
    candidates.pop().map(|(_, p)| p)
}

/// Returns true if any `Discord.exe` process is currently running.
pub fn is_discord_running() -> bool {
    Command::new("tasklist")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/FI", "IMAGENAME eq Discord.exe", "/NH"])
        .output()
        .map(|o| {
            let out = String::from_utf8_lossy(&o.stdout);
            out.to_ascii_lowercase().contains("discord.exe")
        })
        .unwrap_or(true)
}

/// Ensure CurrentUser\Root trusts `certs/ca_cert.pem` (cached via `certs/.ca_installed` so 0 processes spawn on normal starts).
pub fn ensure_root_ca(cert_path: &Path) {
    if !cert_path.exists() {
        return;
    }
    let marker = cert_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".ca_installed");
    if marker.exists() {
        return;
    }

    let ps_check = r#"
$store = New-Object System.Security.Cryptography.X509Certificates.X509Store("Root", "CurrentUser")
$store.Open("ReadOnly")
$ok = ($store.Certificates | Where-Object { $_.Subject -like "*PhoenixMod Local Root CA*" }).Count -gt 0
$store.Close()
if ($ok) { exit 0 } else { exit 1 }
"#;
    let installed = hidden_ps(ps_check).map(|s| s.success()).unwrap_or(false);
    if installed {
        let _ = std::fs::write(&marker, "ok");
        return;
    }

    let ok = Command::new("certutil")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-user", "-addstore", "Root", &cert_path.to_string_lossy()])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        let _ = std::fs::write(&marker, "ok");
    }
}

/// One-time silent Windows setup: Desktop shortcut `PhoenixMod.lnk` + crash-safety `--cleanup-only` on login
/// (does NOT auto-launch the mod on boot, so clicking the normal Discord icon launches vanilla Phoenix).
pub fn ensure_windows_integration() {
    let marker = Path::new("certs/.integrated");
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return,
    };
    let exe_str = exe.to_string_lossy().to_string();
    let expected_marker = format!("v2-ondemand:{}", exe_str);

    if let Ok(prev) = std::fs::read_to_string(marker) {
        if prev.trim() == expected_marker {
            return; // Already configured for this exe path — 0 processes spawned!
        }
    }

    let icon_path = find_phoenix_exe()
        .and_then(|p| p.parent().map(|d| d.join("app.ico")))
        .filter(|p| p.exists())
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| exe_str.clone());

    let exe_esc = exe_str.replace('\'', "''");
    let work_esc = std::env::current_dir()
        .unwrap_or_default()
        .to_string_lossy()
        .replace('\'', "''");
    let icon_esc = icon_path.replace('\'', "''");

    let ps = format!(
        r#"
Set-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'PhoenixMod' -Value '"{exe_esc}" --cleanup-only'

$desktop = [Environment]::GetFolderPath('Desktop')
$lnkPath = Join-Path $desktop 'PhoenixMod.lnk'
$ws = New-Object -ComObject WScript.Shell
$sc = $ws.CreateShortcut($lnkPath)
$sc.TargetPath = '{exe_esc}'
$sc.WorkingDirectory = '{work_esc}'
$sc.IconLocation = '{icon_esc},0'
$sc.Description = 'Discord Phoenix + PhoenixMod'
$sc.Save()
"#
    );

    if hidden_ps(&ps).map(|s| s.success()).unwrap_or(false) {
        let _ = std::fs::write(marker, &expected_marker);
    }
}

/// Ensure `127.0.0.1 discord.com` and `127.0.0.1 gateway.discord.gg` sit at the top of Windows `hosts`.
/// Tries direct pure-Rust write first (0 UAC); falls back to one-time UAC that also grants user Modify ACL.
pub fn ensure_hosts() {
    let hosts_path = hosts_file_path();

    let existing_raw = std::fs::read_to_string(&hosts_path).unwrap_or_default();
    let mut lines = existing_raw.lines();
    let l1 = lines.next().unwrap_or("");
    let l2 = lines.next().unwrap_or("");
    if l1.contains("127.0.0.1")
        && l1.contains("discord.com")
        && l1.contains("# phoenix_mod")
        && l2.contains("127.0.0.1")
        && l2.contains("gateway.discord.gg")
        && l2.contains("# phoenix_mod")
    {
        return;
    }

    let mut new_lines = vec![
        "127.0.0.1 discord.com # phoenix_mod".to_string(),
        "127.0.0.1 gateway.discord.gg # phoenix_mod".to_string(),
    ];
    for line in existing_raw.lines() {
        if !line.contains("# phoenix_mod") {
            new_lines.push(line.to_string());
        }
    }
    let body = format!("{}\r\n", new_lines.join("\r\n"));

    if std::fs::write(&hosts_path, &body).is_ok() {
        flush_dns();
        return;
    }

    let tmp_script = std::env::temp_dir().join("phoenix_mod_hosts_add.ps1");
    let script_body = r#"$hostsPath = "$env:SystemRoot\System32\drivers\etc\hosts"
icacls $hostsPath /grant "$($env:USERNAME):(M)" | Out-Null
$existing = @(Get-Content -Path $hostsPath -ErrorAction SilentlyContinue | Where-Object { $_ -notmatch '# phoenix_mod' })
$header = @(
    "127.0.0.1 discord.com # phoenix_mod",
    "127.0.0.1 gateway.discord.gg # phoenix_mod"
)
Set-Content -Path $hostsPath -Value ($header + $existing) -Encoding ASCII
ipconfig /flushdns | Out-Null
"#;
    if std::fs::write(&tmp_script, script_body).is_ok() {
        let arg = format!(
            "Start-Process powershell -Verb RunAs -WindowStyle Hidden -Wait -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','{}'",
            tmp_script.to_string_lossy()
        );
        let _ = hidden_ps(&arg);
        let _ = std::fs::remove_file(&tmp_script);
    }
}

/// Remove `# phoenix_mod` lines from Windows `hosts` (pure-Rust direct write, 0 UAC when writable).
pub fn remove_hosts_entries() {
    let hosts_path = hosts_file_path();
    let Ok(content) = std::fs::read_to_string(&hosts_path) else {
        return;
    };
    if !content.contains("# phoenix_mod") {
        return;
    }

    let kept: Vec<&str> = content
        .lines()
        .filter(|l| !l.contains("# phoenix_mod"))
        .collect();
    let new_body = if kept.is_empty() {
        String::new()
    } else {
        format!("{}\r\n", kept.join("\r\n"))
    };

    if std::fs::write(&hosts_path, &new_body).is_ok() {
        flush_dns();
        return;
    }

    let tmp_script = std::env::temp_dir().join("phoenix_mod_hosts_rm.ps1");
    let script_body = r#"$hostsPath = "$env:SystemRoot\System32\drivers\etc\hosts"
$existing = @(Get-Content -Path $hostsPath -ErrorAction SilentlyContinue | Where-Object { $_ -notmatch '# phoenix_mod' })
Set-Content -Path $hostsPath -Value $existing -Encoding ASCII
ipconfig /flushdns | Out-Null
"#;
    if std::fs::write(&tmp_script, script_body).is_ok() {
        let arg = format!(
            "Start-Process powershell -Verb RunAs -WindowStyle Hidden -Wait -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','{}'",
            tmp_script.to_string_lossy()
        );
        let _ = hidden_ps(&arg);
        let _ = std::fs::remove_file(&tmp_script);
    }
}

/// Deactivate mod routing (`hosts` + `ProxyOverride`) so vanilla Discord Phoenix connects normally.
pub fn deactivate_routing() {
    remove_proxy_override();
    remove_hosts_entries();
}

/// Clear boot-state and trim oversized Phoenix logs, then launch (or restart) Discord Phoenix with RUST_LOG=error.
pub fn launch_or_restart_discord(kill_existing: bool) {
    RESTARTING_DISCORD.store(true, Ordering::SeqCst);

    if kill_existing {
        let _ = Command::new("taskkill")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["/F", "/IM", "Discord.exe"])
            .status();
        std::thread::sleep(std::time::Duration::from_millis(350));
    }

    if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
        let data_dir = PathBuf::from(local_app).join("Discord-PhoenixData");
        let _ = std::fs::remove_file(data_dir.join("boot-state"));
        if let Ok(entries) = std::fs::read_dir(data_dir.join("logs")) {
            for e in entries.flatten() {
                if e.metadata().map(|m| m.len() > 5 * 1024 * 1024).unwrap_or(false) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }

    if let Some(exe) = find_phoenix_exe() {
        let bundle = std::env::current_dir()
            .unwrap_or_default()
            .join("certs")
            .join("ca-bundle.pem");
        let _ = Command::new(exe)
            .env("RUST_LOG", "error")
            .env("SSL_CERT_FILE", bundle)
            .spawn();
    }

    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(4));
        RESTARTING_DISCORD.store(false, Ordering::SeqCst);
    });
}

/// Complete rollback: remove autostart, Desktop shortcut, ProxyOverride, `# phoenix_mod` in hosts, and markers.
pub fn full_uninstall() {
    let _ = std::fs::remove_file("certs/.integrated");
    let _ = std::fs::remove_file("certs/.ca_installed");

    let ps = r#"
Remove-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'PhoenixMod' -ErrorAction SilentlyContinue
$lnk = Join-Path ([Environment]::GetFolderPath('Desktop')) 'PhoenixMod.lnk'
if (Test-Path $lnk) { Remove-Item $lnk -Force -ErrorAction SilentlyContinue }
"#;
    let _ = hidden_ps(ps);
    deactivate_routing();
}

/// Open the lightweight Discord-dark settings GUI in an app-style Edge/Chrome window (fallback: default browser).
pub fn open_settings_gui(port: u16) {
    let url = format!("http://127.0.0.1:{}", port);
    let edge_paths = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ];
    for edge in edge_paths {
        if Path::new(edge).exists() {
            if Command::new(edge)
                .args([&format!("--app={}", url), "--window-size=560,760"])
                .spawn()
                .is_ok()
            {
                return;
            }
        }
    }
    let _ = Command::new("cmd")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/C", "start", "", &url])
        .spawn();
}
