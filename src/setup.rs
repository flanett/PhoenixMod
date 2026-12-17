use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn hidden_ps(script: &str) -> std::io::Result<std::process::ExitStatus> {
    Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", script])
        .status()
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

/// One-time silent Windows setup: ProxyOverride + HKCU\...\Run autostart + Desktop shortcut `PhoenixMod.lnk`.
pub fn ensure_windows_integration() {
    let marker = Path::new("certs/.integrated");
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return,
    };
    let exe_str = exe.to_string_lossy().to_string();

    if let Ok(prev) = std::fs::read_to_string(marker) {
        if prev.trim() == exe_str {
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
$p = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
$ov = (Get-ItemProperty -Path $p -Name ProxyOverride -ErrorAction SilentlyContinue).ProxyOverride
if (-not $ov) {{ $ov = 'localhost;127.*;<local>' }}
$items = [System.Collections.Generic.List[string]]::new()
foreach ($part in ($ov -split ';')) {{ if ($part -and -not $items.Contains($part)) {{ $items.Add($part) }} }}
foreach ($dom in @('discord.com', 'gateway.discord.gg')) {{ if (-not $items.Contains($dom)) {{ $items.Add($dom) }} }}
Set-ItemProperty -Path $p -Name ProxyOverride -Value ($items -join ';')

Set-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'PhoenixMod' -Value '"{exe_esc}" --autostart'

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
        let _ = std::fs::write(marker, &exe_str);
    }
}

/// Ensure `127.0.0.1 discord.com` and `127.0.0.1 gateway.discord.gg` sit at the top of Windows `hosts`.
pub fn ensure_hosts() {
    let hosts_path = PathBuf::from(
        std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()),
    )
    .join(r"System32\drivers\etc\hosts");

    if let Ok(content) = std::fs::read_to_string(&hosts_path) {
        let mut lines = content.lines();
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
    }

    let tmp_script = std::env::temp_dir().join("phoenix_mod_hosts_add.ps1");
    let script_body = r#"$hostsPath = "$env:SystemRoot\System32\drivers\etc\hosts"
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

/// Clear boot-state and trim oversized Phoenix logs, then launch (or restart) Discord Phoenix with RUST_LOG=error.
pub fn launch_or_restart_discord(kill_existing: bool) {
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
}

/// Complete rollback: remove autostart, Desktop shortcut, ProxyOverride, `# phoenix_mod` in hosts, and markers.
pub fn full_uninstall() {
    let _ = std::fs::remove_file("certs/.integrated");
    let _ = std::fs::remove_file("certs/.ca_installed");

    let ps = r#"
Remove-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'PhoenixMod' -ErrorAction SilentlyContinue
$lnk = Join-Path ([Environment]::GetFolderPath('Desktop')) 'PhoenixMod.lnk'
if (Test-Path $lnk) { Remove-Item $lnk -Force -ErrorAction SilentlyContinue }
$p = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
$ov = (Get-ItemProperty -Path $p -Name ProxyOverride -ErrorAction SilentlyContinue).ProxyOverride
if ($ov) {
    $filtered = ($ov -split ';') | Where-Object { $_ -and $_ -ne 'discord.com' -and $_ -ne 'gateway.discord.gg' }
    Set-ItemProperty -Path $p -Name ProxyOverride -Value ($filtered -join ';')
}
"#;
    let _ = hidden_ps(ps);

    let hosts_path = PathBuf::from(
        std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()),
    )
    .join(r"System32\drivers\etc\hosts");

    if let Ok(content) = std::fs::read_to_string(&hosts_path) {
        if content.contains("# phoenix_mod") {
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
    }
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
