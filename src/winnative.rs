//! p591: the rest of Windows' settings, read and changed from Dynamic Notch's own Settings window so that nothing
//! opens Windows' Settings app: Wi-Fi networks, network adapters, VPN and proxy, apps and the apps that open at sign
//! in, notifications per app, privacy per app, Windows Security, Windows Update, displays, sound devices and the
//! volume of each app, time zones, storage clean-up, accessibility and more.
//!
//! Slow things (a Wi-Fi scan, a list from PowerShell) run on a thread of their own (see `job`); quick ones (the
//! registry, a system parameter) run when a control is used. Nothing here runs in the background otherwise.
//! Changes that need an administrator go through Windows' own consent prompt (UAC), never a password box of ours.

use std::os::windows::process::CommandExt;
use std::sync::{Arc, Mutex};

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_BINARY, REG_DWORD, REG_SZ, RRF_RT_ANY, RRF_RT_REG_DWORD,
    RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

/// One thing in a list of a page: a network, an app, a device, an update…
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Entry {
    /// What it is known by (an id, a path, a registry name).
    pub key: String,
    pub name: String,
    /// A second line or a value in grey.
    pub detail: String,
    /// On or off, where it has a switch.
    pub on: Option<bool>,
    /// A number (a signal's bars, a size in bytes, a kind).
    pub n: i64,
    /// More: an icon's file, a command, a registry key.
    pub path: String,
}

/// Something read on a thread: empty until it is ready.
pub type Job<T> = Arc<Mutex<Option<T>>>;

/// Read something on a thread of its own.
pub fn job<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Job<T> {
    let j: Job<T> = Arc::new(Mutex::new(None));
    let j2 = j.clone();
    let _ = std::thread::Builder::new().name("settings-read".into()).spawn(move || {
        let v = f();
        if let Ok(mut g) = j2.lock() {
            *g = Some(v);
        }
    });
    j
}

/// What a job has brought (a copy), if it is ready.
pub fn ready<T: Clone>(j: &Job<T>) -> Option<T> {
    j.lock().ok().and_then(|g| g.clone())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// -- running things -------------------------------------------------------------------------------------------------

const NO_WINDOW: u32 = 0x0800_0000;

/// Run a program without a window; what it printed (None when it could not start).
pub fn run(exe: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(exe).args(args).creation_flags(NO_WINDOW).output().ok()?;
    let mut s = String::from_utf8_lossy(&out.stdout).to_string();
    if s.trim().is_empty() {
        s = String::from_utf8_lossy(&out.stderr).to_string();
    }
    Some(s)
}

/// Run a program without a window; whether it ended well.
pub fn run_ok(exe: &str, args: &[&str]) -> bool {
    std::process::Command::new(exe).args(args).creation_flags(NO_WINDOW).status().is_ok_and(|s| s.success())
}

/// Start a program and leave it running.
pub fn start(exe: &str, args: &[&str]) -> bool {
    std::process::Command::new(exe).args(args).spawn().is_ok()
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// A PowerShell script, encoded so nothing in it needs quoting.
fn encoded(script: &str) -> String {
    let full =
        format!("$ProgressPreference='SilentlyContinue';[Console]::OutputEncoding=[Text.Encoding]::UTF8;{script}");
    let bytes: Vec<u8> = full.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    b64(&bytes)
}

/// Run a PowerShell script without a window; what it printed.
pub fn ps(script: &str) -> String {
    let enc = encoded(script);
    run("powershell.exe", &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &enc])
        .unwrap_or_default()
}

/// The lines a PowerShell script printed, each split at its tabs.
pub fn ps_rows(script: &str) -> Vec<Vec<String>> {
    ps(script)
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.split('\t').map(|s| s.trim().to_string()).collect())
        .collect()
}

/// Text put safely inside a PowerShell single-quoted string.
pub fn psq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Run a program as administrator: Windows asks the user (UAC) first. Waits for it; its exit code, or None when the
/// user said no or it could not start.
pub fn admin(exe: &str, args: &str, hidden: bool) -> Option<u32> {
    let (verb, file, params) = (wide("runas"), wide(exe), wide(args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: if hidden { SW_HIDE.0 } else { 1 },
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).ok()?;
        if info.hProcess.is_invalid() {
            return Some(0);
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 0u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        Some(code)
    }
}

/// A PowerShell script run as administrator (after Windows' consent prompt); its exit code.
pub fn admin_ps(script: &str) -> Option<u32> {
    let enc = encoded(script);
    admin(
        "powershell.exe",
        &format!("-NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -EncodedCommand {enc}"),
        true,
    )
}

/// Open a program or a file as Windows would on a double click (an uninstaller asks for consent itself).
pub fn shell(file: &str, args: &str) -> bool {
    let (verb, f, a) = (wide("open"), wide(file), wide(args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(f.as_ptr()),
        lpParameters: if args.is_empty() { PCWSTR::null() } else { PCWSTR(a.as_ptr()) },
        nShow: 1,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info).is_ok() }
}

/// A program's command line split into the program and the rest.
pub fn split_cmd(cmd: &str) -> (String, String) {
    let c = cmd.trim();
    if let Some(rest) = c.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return (rest[..end].to_string(), rest[end + 1..].trim().to_string());
        }
    }
    let low = c.to_ascii_lowercase();
    if let Some(i) = low.find(".exe") {
        return (c[..i + 4].to_string(), c[i + 4..].trim().to_string());
    }
    match c.split_once(' ') {
        Some((a, b)) => (a.to_string(), b.trim().to_string()),
        None => (c.to_string(), String::new()),
    }
}

/// Whether a program is running (by its file name, such as "magnify.exe").
pub fn running(exe: &str) -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(exe) {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}

// -- the registry ---------------------------------------------------------------------------------------------------

pub const HKCU: HKEY = HKEY_CURRENT_USER;
pub const HKLM: HKEY = HKEY_LOCAL_MACHINE;

pub fn reg_dword(root: HKEY, key: &str, name: &str) -> Option<u32> {
    let (k, n) = (wide(key), wide(name));
    let mut v = 0u32;
    let mut len = 4u32;
    let r = unsafe {
        RegGetValueW(
            root,
            PCWSTR(k.as_ptr()),
            PCWSTR(n.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as _),
            Some(&mut len),
        )
    };
    (r.0 == 0).then_some(v)
}

pub fn set_dword(root: HKEY, key: &str, name: &str, v: u32) -> bool {
    let (k, n) = (wide(key), wide(name));
    unsafe {
        RegSetKeyValueW(root, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), REG_DWORD.0, Some(&v as *const u32 as _), 4)
    }
    .0 == 0
}

pub fn reg_str(root: HKEY, key: &str, name: &str) -> Option<String> {
    let (k, n) = (wide(key), wide(name));
    let mut len = 0u32;
    unsafe {
        let r = RegGetValueW(root, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_REG_SZ, None, None, Some(&mut len));
        if r.0 != 0 || len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize / 2 + 1];
        let r = RegGetValueW(
            root,
            PCWSTR(k.as_ptr()),
            PCWSTR(n.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as _),
            Some(&mut len),
        );
        if r.0 != 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

pub fn set_str(root: HKEY, key: &str, name: &str, v: &str) -> bool {
    let (k, n, w) = (wide(key), wide(name), wide(v));
    unsafe {
        RegSetKeyValueW(
            root,
            PCWSTR(k.as_ptr()),
            PCWSTR(n.as_ptr()),
            REG_SZ.0,
            Some(w.as_ptr() as _),
            (w.len() * 2) as u32,
        )
    }
    .0 == 0
}

fn reg_bin(root: HKEY, key: &str, name: &str) -> Option<Vec<u8>> {
    let (k, n) = (wide(key), wide(name));
    let mut buf = vec![0u8; 64];
    let mut len = buf.len() as u32;
    let r = unsafe {
        RegGetValueW(
            root,
            PCWSTR(k.as_ptr()),
            PCWSTR(n.as_ptr()),
            RRF_RT_ANY,
            None,
            Some(buf.as_mut_ptr() as _),
            Some(&mut len),
        )
    };
    (r.0 == 0).then(|| buf[..len as usize].to_vec())
}

fn set_bin(root: HKEY, key: &str, name: &str, v: &[u8]) -> bool {
    let (k, n) = (wide(key), wide(name));
    unsafe {
        RegSetKeyValueW(
            root,
            PCWSTR(k.as_ptr()),
            PCWSTR(n.as_ptr()),
            REG_BINARY.0,
            Some(v.as_ptr() as _),
            v.len() as u32,
        )
    }
    .0 == 0
}

fn open_key(root: HKEY, key: &str, wow64: bool) -> Option<HKEY> {
    let k = wide(key);
    let mut h = HKEY::default();
    let access = if wow64 { KEY_READ } else { KEY_READ | KEY_WOW64_64KEY };
    (unsafe { RegOpenKeyExW(root, PCWSTR(k.as_ptr()), None, access, &mut h) }.0 == 0).then_some(h)
}

/// The names of a key's sub-keys.
pub fn subkeys(root: HKEY, key: &str) -> Vec<String> {
    let Some(h) = open_key(root, key, false) else { return Vec::new() };
    let mut out = Vec::new();
    let mut i = 0u32;
    loop {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let r = unsafe {
            RegEnumKeyExW(h, i, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None)
        };
        if r.0 != 0 {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
        i += 1;
    }
    unsafe {
        let _ = RegCloseKey(h);
    }
    out
}

/// The names of a key's values (and their kind).
fn value_names(root: HKEY, key: &str) -> Vec<(String, u32)> {
    let Some(h) = open_key(root, key, false) else { return Vec::new() };
    let mut out = Vec::new();
    let mut i = 0u32;
    loop {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let mut kind = 0u32;
        let r = unsafe {
            RegEnumValueW(
                h,
                i,
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                Some(&mut kind),
                None,
                None,
            )
        };
        if r.0 != 0 {
            break;
        }
        out.push((String::from_utf16_lossy(&buf[..len as usize]), kind));
        i += 1;
    }
    unsafe {
        let _ = RegCloseKey(h);
    }
    out
}

/// Tell every window a setting changed ("intl", "ImmersiveColorSet", "Environment", "TraySettings" or "").
pub fn broadcast(what: &str) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };
    let w = wide(what);
    let l = if what.is_empty() { 0 } else { w.as_ptr() as isize };
    unsafe {
        let mut res = 0usize;
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(l),
            SMTO_ABORTIFHUNG,
            500,
            Some(&mut res),
        );
    }
}

fn spi(action: u32, ui: u32, pv: *mut std::ffi::c_void, save: bool) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SYSTEM_PARAMETERS_INFO_ACTION,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    let flags = if save { SPIF_UPDATEINIFILE | SPIF_SENDCHANGE } else { SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0) };
    unsafe { SystemParametersInfoW(SYSTEM_PARAMETERS_INFO_ACTION(action), ui, Some(pv), flags).is_ok() }
}

fn spi_u32(action: u32) -> u32 {
    let mut v = 0u32;
    spi(action, 0, &mut v as *mut u32 as _, false);
    v
}

// -- Wi-Fi ----------------------------------------------------------------------------------------------------------

fn ro() {
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
}

fn wifi_adapter() -> Option<windows::Devices::WiFi::WiFiAdapter> {
    use windows::Devices::WiFi::WiFiAdapter;
    ro();
    let _ = WiFiAdapter::RequestAccessAsync().ok()?.join();
    let list = WiFiAdapter::FindAllAdaptersAsync().ok()?.join().ok()?;
    list.GetAt(0).ok()
}

/// The network the PC is on now (its name), if any.
fn wifi_current(a: &windows::Devices::WiFi::WiFiAdapter) -> Option<String> {
    let p = a.NetworkAdapter().ok()?.GetConnectedProfileAsync().ok()?.join().ok()?;
    let ssid = p.WlanConnectionProfileDetails().ok().and_then(|d| d.GetConnectedSsid().ok()).map(|s| s.to_string());
    ssid.filter(|s| !s.is_empty()).or_else(|| p.ProfileName().ok().map(|s| s.to_string()))
}

/// The Wi-Fi networks in reach, strongest first: key = name, n = bars (0–4), on = whether it is the one in use,
/// path = "lock" when it needs a password, detail = the kind of security. Blocking.
pub fn wifi_scan() -> Result<Vec<Entry>, String> {
    use windows::Networking::Connectivity::NetworkAuthenticationType as A;
    let a = wifi_adapter().ok_or("No Wi-Fi adapter")?;
    let _ = a.ScanAsync().map_err(|e| e.to_string())?.join();
    let cur = wifi_current(&a);
    let nets = a.NetworkReport().map_err(|e| e.to_string())?.AvailableNetworks().map_err(|e| e.to_string())?;
    let mut out: Vec<Entry> = Vec::new();
    for i in 0..nets.Size().unwrap_or(0) {
        let Ok(n) = nets.GetAt(i) else { continue };
        let ssid = n.Ssid().map(|s| s.to_string()).unwrap_or_default();
        if ssid.trim().is_empty() {
            continue;
        }
        let bars = n.SignalBars().unwrap_or(0) as i64;
        let auth = n.SecuritySettings().and_then(|s| s.NetworkAuthenticationType()).unwrap_or(A::None);
        let open = auth == A::Open80211 || auth == A::None || auth == A::Unknown;
        let kind = match auth {
            A::Wpa3Sae | A::Wpa3 => "WPA3",
            A::RsnaPsk | A::Rsna => "WPA2",
            A::WpaPsk | A::Wpa => "WPA",
            A::Owe => "Enhanced Open",
            _ if open => "Open",
            _ => "Secured",
        };
        let e = Entry {
            key: ssid.clone(),
            on: Some(cur.as_deref() == Some(ssid.as_str())),
            name: ssid,
            detail: kind.into(),
            n: bars,
            path: if open { String::new() } else { "lock".into() },
        };
        match out.iter_mut().find(|o| o.key == e.key) {
            Some(o) => {
                if e.n > o.n {
                    o.n = e.n;
                }
            }
            None => out.push(e),
        }
    }
    out.sort_by(|a, b| b.on.cmp(&a.on).then(b.n.cmp(&a.n)).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

/// Join a network (with its password, if it needs one). Blocking; a word for the user.
pub fn wifi_join(ssid: &str, password: Option<&str>) -> Result<String, String> {
    use windows::Devices::WiFi::{WiFiConnectionStatus, WiFiReconnectionKind};
    let a = wifi_adapter().ok_or("No Wi-Fi adapter")?;
    let _ = a.ScanAsync().map_err(|e| e.to_string())?.join();
    let nets = a.NetworkReport().map_err(|e| e.to_string())?.AvailableNetworks().map_err(|e| e.to_string())?;
    let net = (0..nets.Size().unwrap_or(0))
        .filter_map(|i| nets.GetAt(i).ok())
        .filter(|n| n.Ssid().map(|s| s.to_string()).as_deref() == Ok(ssid))
        .max_by_key(|n| n.SignalBars().unwrap_or(0))
        .ok_or("That network is out of reach")?;
    let res = match password.filter(|p| !p.is_empty()) {
        Some(pw) => {
            let cred = windows::Security::Credentials::PasswordCredential::new().map_err(|e| e.to_string())?;
            cred.SetPassword(&HSTRING::from(pw)).map_err(|e| e.to_string())?;
            a.ConnectWithPasswordCredentialAsync(&net, WiFiReconnectionKind::Automatic, &cred)
        }
        None => a.ConnectAsync(&net, WiFiReconnectionKind::Automatic),
    }
    .map_err(|e| e.to_string())?
    .join()
    .map_err(|e| e.to_string())?;
    match res.ConnectionStatus().map_err(|e| e.to_string())? {
        WiFiConnectionStatus::Success => Ok(format!("Joined {ssid}")),
        WiFiConnectionStatus::InvalidCredential => Err("Wrong password".into()),
        WiFiConnectionStatus::NetworkNotAvailable => Err("That network is out of reach".into()),
        WiFiConnectionStatus::Timeout => Err("The network didn't answer".into()),
        WiFiConnectionStatus::AccessRevoked => Err("Windows didn't let Dynamic Notch join networks".into()),
        WiFiConnectionStatus::UnsupportedAuthenticationProtocol => {
            Err("This network needs a sign-in Dynamic Notch can't do (enterprise Wi-Fi)".into())
        }
        _ => Err("Couldn't join that network".into()),
    }
}

/// Leave the network in use.
pub fn wifi_disconnect() -> bool {
    wifi_adapter().is_some_and(|a| a.Disconnect().is_ok())
}

/// The networks Windows remembers (their names). Blocking.
pub fn wifi_known() -> Vec<Entry> {
    let out = run("netsh.exe", &["wlan", "show", "profiles"]).unwrap_or_default();
    let mut v: Vec<Entry> = Vec::new();
    for line in out.lines() {
        // "    All User Profile     : Home" (the words before the colon are in the PC's language)
        if !line.starts_with("    ") {
            continue;
        }
        let Some((_, name)) = line.split_once(" : ") else { continue };
        let name = name.trim();
        if name.is_empty() || name.starts_with('<') || v.iter().any(|e| e.key == name) {
            continue;
        }
        v.push(Entry { key: name.into(), name: name.into(), ..Default::default() });
    }
    v
}

/// Forget a remembered network.
pub fn wifi_forget(name: &str) -> bool {
    run_ok("netsh.exe", &["wlan", "delete", "profile", &format!("name={name}")])
}

// -- networks -------------------------------------------------------------------------------------------------------

/// The network adapters: name, whether it is up, its speed; detail lines in `path` (address, gateway, DNS, MAC,
/// what the hardware is), tab-separated. Blocking.
pub fn adapters() -> Vec<Entry> {
    ps_rows(
        "Get-NetAdapter | Sort-Object Status,Name | ForEach-Object { \
         $i=$_.ifIndex; \
         $ip=(Get-NetIPAddress -InterfaceIndex $i -AddressFamily IPv4 -ErrorAction SilentlyContinue | Select-Object -First 1).IPAddress; \
         $c=Get-NetIPConfiguration -InterfaceIndex $i -ErrorAction SilentlyContinue; \
         $g=$c.IPv4DefaultGateway.NextHop; \
         $d=((Get-DnsClientServerAddress -InterfaceIndex $i -AddressFamily IPv4 -ErrorAction SilentlyContinue).ServerAddresses -join ', '); \
         \"$($_.Name)`t$($_.Status)`t$($_.LinkSpeed)`t$ip`t$g`t$d`t$($_.MacAddress)`t$($_.InterfaceDescription)\" }",
    )
    .into_iter()
    .filter(|r| r.len() >= 8)
    .map(|r| Entry {
        key: r[0].clone(),
        name: r[0].clone(),
        on: Some(r[1].eq_ignore_ascii_case("Up")),
        detail: if r[1].eq_ignore_ascii_case("Up") { r[2].clone() } else { "Not connected".into() },
        path: r[3..].join("\t"),
        n: 0,
    })
    .collect()
}

/// The VPN connections Windows knows: name, connected, server. Blocking.
pub fn vpns() -> Vec<Entry> {
    ps_rows("Get-VpnConnection -ErrorAction SilentlyContinue | ForEach-Object { \"$($_.Name)`t$($_.ConnectionStatus)`t$($_.ServerAddress)\" }")
        .into_iter()
        .filter(|r| r.len() >= 3)
        .map(|r| Entry {
            key: r[0].clone(),
            name: r[0].clone(),
            on: Some(r[1].eq_ignore_ascii_case("Connected")),
            detail: r[2].clone(),
            ..Default::default()
        })
        .collect()
}

/// Connect a VPN (with the sign-in it saved) or disconnect it. Blocking.
pub fn vpn_set(name: &str, on: bool) -> bool {
    if on {
        run_ok("rasdial.exe", &[name])
    } else {
        run_ok("rasdial.exe", &[name, "/disconnect"])
    }
}

const INET: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

/// The manual proxy: on, and its address.
pub fn proxy() -> (bool, String) {
    (reg_dword(HKCU, INET, "ProxyEnable") == Some(1), reg_str(HKCU, INET, "ProxyServer").unwrap_or_default())
}

/// Turn the manual proxy on or off (with an address), and tell Windows' internet settings at once.
pub fn set_proxy(on: bool, server: &str) -> bool {
    let ok = set_dword(HKCU, INET, "ProxyEnable", on as u32)
        && (server.is_empty() || set_str(HKCU, INET, "ProxyServer", server));
    unsafe {
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        if let Ok(lib) = LoadLibraryW(windows::core::w!("wininet.dll")) {
            if let Some(f) = GetProcAddress(lib, windows::core::s!("InternetSetOptionW")) {
                let f: unsafe extern "system" fn(*mut std::ffi::c_void, u32, *mut std::ffi::c_void, u32) -> i32 =
                    std::mem::transmute(f);
                // INTERNET_OPTION_SETTINGS_CHANGED, then INTERNET_OPTION_REFRESH
                f(std::ptr::null_mut(), 39, std::ptr::null_mut(), 0);
                f(std::ptr::null_mut(), 37, std::ptr::null_mut(), 0);
            }
        }
    }
    ok
}

pub fn set_airplane(on: bool) {
    use windows::Devices::Radios::RadioKind;
    for k in [RadioKind::WiFi, RadioKind::Bluetooth, RadioKind::MobileBroadband] {
        crate::sys::radio::set_on(k, !on);
    }
}

/// The printers: name, whether it is the default. Blocking.
pub fn printers() -> Vec<Entry> {
    ps_rows("Get-CimInstance Win32_Printer | ForEach-Object { \"$($_.Name)`t$($_.Default)`t$($_.WorkOffline)\" }")
        .into_iter()
        .filter(|r| r.len() >= 3)
        .map(|r| Entry {
            key: r[0].clone(),
            name: r[0].clone(),
            on: Some(r[1].eq_ignore_ascii_case("True")),
            detail: if r[2].eq_ignore_ascii_case("True") { "Offline".into() } else { String::new() },
            ..Default::default()
        })
        .collect()
}

pub fn set_default_printer(name: &str) -> bool {
    let n = name.replace('\'', "''").replace('\\', "\\\\");
    ps(&format!(
        "$p=Get-CimInstance Win32_Printer -Filter \"Name='{n}'\"; if($p){{ Invoke-CimMethod -InputObject $p -MethodName SetDefaultPrinter | Out-Null; 'ok' }}"
    ))
    .contains("ok")
}

// -- battery --------------------------------------------------------------------------------------------------------

/// Time left on the battery (seconds), when Windows knows it.
pub fn battery_left() -> Option<u32> {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    (s.BatteryLifeTime != u32::MAX && s.ACLineStatus != 1).then_some(s.BatteryLifeTime)
}

/// Energy saver turns on at this battery level (0: never, 100: always). Blocking.
pub fn saver_level() -> Option<u32> {
    let out = run("powercfg.exe", &["/q", "SCHEME_CURRENT", "SUB_ENERGYSAVER", "ESBATTTHRESHOLD"])?;
    // the last two numbers are the plugged-in and the on-battery settings
    let hexes: Vec<u32> = out
        .split_whitespace()
        .filter_map(|w| w.strip_prefix("0x").and_then(|h| u32::from_str_radix(h, 16).ok()))
        .collect();
    hexes.last().copied()
}

pub fn set_saver_level(pct: u32) -> bool {
    run_ok(
        "powercfg.exe",
        &["/setdcvalueindex", "SCHEME_CURRENT", "SUB_ENERGYSAVER", "ESBATTTHRESHOLD", &pct.to_string()],
    ) && run_ok("powercfg.exe", &["/setactive", "SCHEME_CURRENT"])
}

// -- appearance and the taskbar ------------------------------------------------------------------------------------

const DWM: &str = r"Software\Microsoft\Windows\DWM";
const PERS: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
pub const ADV: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
const SEARCH: &str = r"Software\Microsoft\Windows\CurrentVersion\Search";

/// A switch kept as a number in the registry (1 on, 0 off), with what it is when it was never set.
pub fn flag(root: HKEY, key: &str, name: &str, default: bool) -> bool {
    reg_dword(root, key, name).map_or(default, |v| v != 0)
}

pub fn set_flag(root: HKEY, key: &str, name: &str, on: bool) -> bool {
    set_dword(root, key, name, on as u32)
}

pub fn accent_on_titles() -> bool {
    flag(HKCU, DWM, "ColorPrevalence", false)
}

pub fn set_accent_on_titles(on: bool) {
    set_flag(HKCU, DWM, "ColorPrevalence", on);
    broadcast("ImmersiveColorSet");
}

pub fn accent_on_taskbar() -> bool {
    flag(HKCU, PERS, "ColorPrevalence", false)
}

pub fn set_accent_on_taskbar(on: bool) {
    set_flag(HKCU, PERS, "ColorPrevalence", on);
    broadcast("ImmersiveColorSet");
}

/// The taskbar's icons: in the middle (true) or at the left.
pub fn taskbar_centred() -> bool {
    reg_dword(HKCU, ADV, "TaskbarAl").is_none_or(|v| v == 1)
}

pub fn set_taskbar_centred(on: bool) {
    set_dword(HKCU, ADV, "TaskbarAl", on as u32);
    broadcast("TraySettings");
}

/// The search on the taskbar: 0 hidden, 1 an icon, 2 a box, 3 an icon and a label.
pub fn taskbar_search() -> u32 {
    reg_dword(HKCU, SEARCH, "SearchboxTaskbarMode").unwrap_or(2).min(3)
}

pub fn set_taskbar_search(v: u32) {
    set_dword(HKCU, SEARCH, "SearchboxTaskbarMode", v);
    broadcast("TraySettings");
}

pub fn task_view_button() -> bool {
    flag(HKCU, ADV, "ShowTaskViewButton", true)
}

pub fn set_task_view_button(on: bool) {
    set_flag(HKCU, ADV, "ShowTaskViewButton", on);
    broadcast("TraySettings");
}

/// The taskbar hides itself until the pointer reaches the edge.
pub fn taskbar_autohide() -> bool {
    use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_GETSTATE, APPBARDATA};
    let mut d = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, ..Default::default() };
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) & 1 != 0 }
}

pub fn set_taskbar_autohide(on: bool) {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_SETSTATE, APPBARDATA};
    let tray = unsafe {
        windows::Win32::UI::WindowsAndMessaging::FindWindowW(windows::core::w!("Shell_TrayWnd"), PCWSTR::null())
            .unwrap_or_default()
    };
    let mut d = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: tray,
        lParam: LPARAM(if on { 1 } else { 2 }),
        ..Default::default()
    };
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut d);
    }
}

/// The font families installed (for everyone and for this user). Blocking.
pub fn fonts() -> Vec<Entry> {
    let mut names: Vec<String> = Vec::new();
    for root in [HKLM, HKCU] {
        for (n, _) in value_names(root, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts") {
            // "Segoe UI Bold (TrueType)" → "Segoe UI"
            let base = n.split(" (").next().unwrap_or(&n).to_string();
            let mut fam = base.clone();
            for w in [
                " Bold",
                " Italic",
                " Light",
                " Semibold",
                " SemiBold",
                " Black",
                " Semilight",
                " Medium",
                " Thin",
                " Oblique",
                " Regular",
                " ExtraBold",
                " ExtraLight",
                " Condensed",
            ] {
                fam = fam.replace(w, "");
            }
            let fam = fam.split(" & ").next().unwrap_or(&fam).trim().to_string();
            if !fam.is_empty() && !names.contains(&fam) {
                names.push(fam);
            }
        }
    }
    names.sort_by_key(|n| n.to_lowercase());
    names.into_iter().map(|n| Entry { key: n.clone(), name: n, ..Default::default() }).collect()
}

/// A plain colour behind the desktop instead of a picture.
pub fn set_desktop_colour(rgb: u32) -> bool {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::SetSysColors;
    let (r, g, b) = ((rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255);
    set_str(HKCU, r"Control Panel\Colors", "Background", &format!("{r} {g} {b}"));
    let mut empty = wide("");
    spi(0x0014, 0, empty.as_mut_ptr() as _, true);
    let el = [1i32]; // COLOR_DESKTOP
    let col = [COLORREF(r | g << 8 | b << 16)];
    unsafe { SetSysColors(1, el.as_ptr(), col.as_ptr()).is_ok() }
}

// -- displays -------------------------------------------------------------------------------------------------------

/// One display: its device name (for changing it), a friendly name, and its mode now (width, height, refresh rate).
#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    pub device: String,
    pub name: String,
    pub w: u32,
    pub h: u32,
    pub hz: u32,
    /// The sizes it can show (largest first) and, for the size in use, the refresh rates.
    pub sizes: Vec<(u32, u32)>,
    pub rates: Vec<u32>,
}

fn devmode() -> windows::Win32::Graphics::Gdi::DEVMODEW {
    windows::Win32::Graphics::Gdi::DEVMODEW {
        dmSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::DEVMODEW>() as u16,
        ..Default::default()
    }
}

pub fn displays() -> Vec<Display> {
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP,
        ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
    };
    let mut out = Vec::new();
    for i in 0..16u32 {
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool() {
            break;
        }
        if (dd.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP).0 == 0 {
            continue;
        }
        let dev_w: Vec<u16> = dd.DeviceName.iter().copied().take_while(|&c| c != 0).chain(Some(0)).collect();
        let device = String::from_utf16_lossy(&dev_w[..dev_w.len() - 1]);
        // the monitor's own name
        let mut mon = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        let name = if unsafe { EnumDisplayDevicesW(PCWSTR(dev_w.as_ptr()), 0, &mut mon, 0) }.as_bool() {
            let n = mon.DeviceString.iter().position(|&c| c == 0).unwrap_or(0);
            String::from_utf16_lossy(&mon.DeviceString[..n])
        } else {
            String::new()
        };
        let mut cur = devmode();
        if !unsafe { EnumDisplaySettingsW(PCWSTR(dev_w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut cur) }.as_bool() {
            continue;
        }
        let (w, h, hz) = (cur.dmPelsWidth, cur.dmPelsHeight, cur.dmDisplayFrequency);
        let mut sizes: Vec<(u32, u32)> = Vec::new();
        let mut rates: Vec<u32> = Vec::new();
        let mut m = 0u32;
        loop {
            let mut dm = devmode();
            if !unsafe { EnumDisplaySettingsW(PCWSTR(dev_w.as_ptr()), ENUM_DISPLAY_SETTINGS_MODE(m), &mut dm) }
                .as_bool()
            {
                break;
            }
            m += 1;
            if dm.dmBitsPerPel < 24 || dm.dmPelsWidth < 800 {
                continue;
            }
            let s = (dm.dmPelsWidth, dm.dmPelsHeight);
            if !sizes.contains(&s) {
                sizes.push(s);
            }
            if s == (w, h) && dm.dmDisplayFrequency > 1 && !rates.contains(&dm.dmDisplayFrequency) {
                rates.push(dm.dmDisplayFrequency);
            }
        }
        sizes.sort_by(|a, b| (b.0 * b.1).cmp(&(a.0 * a.1)));
        rates.sort_unstable_by(|a, b| b.cmp(a));
        let name = if name.is_empty() { format!("Display {}", out.len() + 1) } else { name };
        out.push(Display { device, name, w, h, hz, sizes, rates });
    }
    out
}

/// Show a display at another size or refresh rate (0: keep). True when Windows took it.
pub fn set_display(device: &str, w: u32, h: u32, hz: u32) -> bool {
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, EnumDisplaySettingsW, CDS_UPDATEREGISTRY, DISP_CHANGE_SUCCESSFUL,
        DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
    };
    let dev = wide(device);
    let mut dm = devmode();
    unsafe {
        if !EnumDisplaySettingsW(PCWSTR(dev.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            return false;
        }
        dm.dmPelsWidth = w;
        dm.dmPelsHeight = h;
        dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
        if hz > 0 {
            dm.dmDisplayFrequency = hz;
            dm.dmFields |= DM_DISPLAYFREQUENCY;
        }
        ChangeDisplaySettingsExW(PCWSTR(dev.as_ptr()), Some(&dm), None, CDS_UPDATEREGISTRY, None)
            == DISP_CHANGE_SUCCESSFUL
    }
}

/// How big things are drawn on the main display (100 %, 125 %…).
pub fn scale_pct() -> u32 {
    use windows::Win32::UI::HiDpi::GetDpiForSystem;
    (unsafe { GetDpiForSystem() } * 100 / 96).max(100)
}

// -- sound ----------------------------------------------------------------------------------------------------------

/// The apps playing sound now: key = process id, name, n = volume in hundredths, on = muted. Blocking.
pub fn app_volumes() -> Vec<Entry> {
    use windows::core::Interface;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume,
        MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    let mut out: Vec<Entry> = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
            return out;
        };
        let Ok(dev) = en.GetDefaultAudioEndpoint(eRender, eConsole) else { return out };
        let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { return out };
        let Ok(list) = mgr.GetSessionEnumerator() else { return out };
        for i in 0..list.GetCount().unwrap_or(0) {
            let Ok(c) = list.GetSession(i) else { continue };
            let Ok(c2) = c.cast::<IAudioSessionControl2>() else { continue };
            let pid = c2.GetProcessId().unwrap_or(0);
            let name = if c2.IsSystemSoundsSession().is_ok() && c2.IsSystemSoundsSession().0 == 0 {
                "System sounds".to_string()
            } else if pid == 0 {
                continue;
            } else {
                process_name(pid)
            };
            if name.is_empty() || out.iter().any(|e| e.name == name) {
                continue;
            }
            let Ok(v) = c.cast::<ISimpleAudioVolume>() else { continue };
            let level = v.GetMasterVolume().unwrap_or(1.0);
            let muted = v.GetMute().map(|b| b.as_bool()).unwrap_or(false);
            out.push(Entry {
                key: pid.to_string(),
                name,
                n: (level * 100.0).round() as i64,
                on: Some(muted),
                ..Default::default()
            });
        }
    }
    out
}

/// Set one app's volume (0–1) by its process id. Blocking.
pub fn set_app_volume(pid: u32, level: f32) {
    use windows::core::Interface;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume,
        MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return };
        let Ok(dev) = en.GetDefaultAudioEndpoint(eRender, eConsole) else { return };
        let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { return };
        let Ok(list) = mgr.GetSessionEnumerator() else { return };
        for i in 0..list.GetCount().unwrap_or(0) {
            let Ok(c) = list.GetSession(i) else { continue };
            let Ok(c2) = c.cast::<IAudioSessionControl2>() else { continue };
            if c2.GetProcessId().unwrap_or(u32::MAX) != pid {
                continue;
            }
            if let Ok(v) = c.cast::<ISimpleAudioVolume>() {
                let _ = v.SetMasterVolume(level.clamp(0.0, 1.0), std::ptr::null());
                let _ = v.SetMute(false, std::ptr::null());
            }
        }
    }
}

/// A process's name, made friendly ("chrome.exe" → "Chrome").
fn process_name(pid: u32) -> String {
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 520];
        let mut n = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..n as usize]);
        let stem = std::path::Path::new(&path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        pretty(&stem)
    }
}

/// "msedge" → "Msedge", "spotify" → "Spotify" (the first letter up).
fn pretty(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

// -- notifications and focus ----------------------------------------------------------------------------------------

const PUSH: &str = r"Software\Microsoft\Windows\CurrentVersion\PushNotifications";
const NOTI: &str = r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings";

/// Banners from apps and Windows at all.
pub fn toasts_on() -> bool {
    flag(HKCU, PUSH, "ToastEnabled", true)
}

pub fn set_toasts_on(on: bool) {
    set_flag(HKCU, PUSH, "ToastEnabled", on);
    broadcast("");
}

pub fn toasts_on_lock() -> bool {
    flag(HKCU, NOTI, "NOC_GLOBAL_SETTING_ALLOW_TOASTS_ABOVE_LOCK", true)
}

pub fn set_toasts_on_lock(on: bool) {
    set_flag(HKCU, NOTI, "NOC_GLOBAL_SETTING_ALLOW_TOASTS_ABOVE_LOCK", on);
}

pub fn toast_sound() -> bool {
    flag(HKCU, NOTI, "NOC_GLOBAL_SETTING_ALLOW_NOTIFICATION_SOUND", true)
}

pub fn set_toast_sound(on: bool) {
    set_flag(HKCU, NOTI, "NOC_GLOBAL_SETTING_ALLOW_NOTIFICATION_SOUND", on);
}

/// An app's id for notifications made readable ("Microsoft.WindowsStore_8wekyb3d8bbwe!App" → "Windows Store").
fn app_name_of(aumid: &str) -> String {
    let base = aumid.split('!').next().unwrap_or(aumid);
    let base = base.split('_').next().unwrap_or(base);
    let base = base.rsplit(['\\', '/']).next().unwrap_or(base);
    let base = base.trim_end_matches(".exe");
    let last = base.rsplit('.').next().unwrap_or(base);
    let last = if last.len() < 3 { base } else { last };
    // "WindowsStore" → "Windows Store", "SecurityAndMaintenance" → "Security And Maintenance"
    let mut out = String::new();
    let chars: Vec<char> = last.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if i > 0 && c.is_uppercase() && chars[i - 1].is_lowercase() {
            out.push(' ');
        }
        out.push(*c);
    }
    pretty(&out)
}

/// The apps that have sent notifications: key = their id, on = allowed. Blocking.
pub fn toast_apps() -> Vec<Entry> {
    let mut v: Vec<Entry> = subkeys(HKCU, NOTI)
        .into_iter()
        .filter(|k| !k.starts_with("Windows.Defender") && !k.contains("{"))
        .map(|k| {
            let on = reg_dword(HKCU, &format!(r"{NOTI}\{k}"), "Enabled").is_none_or(|v| v != 0);
            Entry { name: app_name_of(&k), key: k, on: Some(on), ..Default::default() }
        })
        .filter(|e| !e.name.is_empty())
        .collect();
    v.sort_by_key(|e| e.name.to_lowercase());
    v.dedup_by(|a, b| a.name == b.name);
    v
}

pub fn set_toast_app(aumid: &str, on: bool) -> bool {
    set_flag(HKCU, &format!(r"{NOTI}\{aumid}"), "Enabled", on)
}

// -- the lock screen and the screen saver ---------------------------------------------------------------------------

pub fn saver_on() -> bool {
    let mut v = 0i32;
    spi(0x0010, 0, &mut v as *mut i32 as _, false);
    v != 0
}

pub fn set_saver_on(on: bool) {
    spi(0x0011, on as u32, std::ptr::null_mut(), true);
}

pub fn saver_wait() -> u32 {
    spi_u32(0x000E)
}

pub fn set_saver_wait(secs: u32) {
    spi(0x000F, secs, std::ptr::null_mut(), true);
}

pub fn saver_secure() -> bool {
    let mut v = 0i32;
    spi(0x0076, 0, &mut v as *mut i32 as _, false);
    v != 0
}

pub fn set_saver_secure(on: bool) {
    spi(0x0077, on as u32, std::ptr::null_mut(), true);
}

/// The screen saver chosen (its file), if any.
pub fn saver_file() -> String {
    reg_str(HKCU, r"Control Panel\Desktop", "SCRNSAVE.EXE").unwrap_or_default()
}

/// The screen savers Windows has: key = file, name.
pub fn savers() -> Vec<Entry> {
    let dir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()) + r"\System32";
    let mut v: Vec<Entry> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let p = e.path();
                    (p.extension().is_some_and(|x| x.eq_ignore_ascii_case("scr"))).then(|| {
                        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                        let name = match stem.to_lowercase().as_str() {
                            "scrnsave" => "Blank".to_string(),
                            "sstext3d" => "3D Text".to_string(),
                            "photoscreensaver" => "Photos".to_string(),
                            _ => pretty(&stem),
                        };
                        Entry { key: p.to_string_lossy().to_string(), name, ..Default::default() }
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

pub fn set_saver_file(path: &str) {
    set_str(HKCU, r"Control Panel\Desktop", "SCRNSAVE.EXE", path);
    set_saver_on(!path.is_empty());
}

// -- privacy and security -------------------------------------------------------------------------------------------

const CONSENT: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";

/// Whether apps may use a capability ("location", "webcam", "microphone", "graphicsCaptureProgrammatic").
pub fn consent(cap: &str) -> bool {
    reg_str(HKCU, &format!(r"{CONSENT}\{cap}"), "Value").is_none_or(|v| !v.eq_ignore_ascii_case("Deny"))
}

pub fn set_consent(cap: &str, on: bool) -> bool {
    set_str(HKCU, &format!(r"{CONSENT}\{cap}"), "Value", if on { "Allow" } else { "Deny" })
}

/// The apps that asked for a capability: key = their registry key under the capability, on = allowed.
pub fn consent_apps(cap: &str) -> Vec<Entry> {
    let base = format!(r"{CONSENT}\{cap}");
    let mut v = Vec::new();
    for k in subkeys(HKCU, &base) {
        if k == "NonPackaged" {
            for d in subkeys(HKCU, &format!(r"{base}\NonPackaged")) {
                let path = d.replace('#', "\\");
                let stem = std::path::Path::new(&path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                let on = reg_str(HKCU, &format!(r"{base}\NonPackaged\{d}"), "Value")
                    .is_none_or(|x| !x.eq_ignore_ascii_case("Deny"));
                v.push(Entry {
                    key: format!(r"NonPackaged\{d}"),
                    name: pretty(&stem),
                    detail: "Desktop app".into(),
                    on: Some(on),
                    path,
                    n: 0,
                });
            }
            continue;
        }
        let on = reg_str(HKCU, &format!(r"{base}\{k}"), "Value").is_none_or(|x| !x.eq_ignore_ascii_case("Deny"));
        v.push(Entry { name: app_name_of(&k), key: k, on: Some(on), ..Default::default() });
    }
    v.sort_by_key(|e| e.name.to_lowercase());
    v
}

pub fn set_consent_app(cap: &str, key: &str, on: bool) -> bool {
    set_str(HKCU, &format!(r"{CONSENT}\{cap}\{key}"), "Value", if on { "Allow" } else { "Deny" })
}

/// Desktop apps (not from the Store) may use a capability at all.
pub fn consent_desktop(cap: &str) -> bool {
    reg_str(HKCU, &format!(r"{CONSENT}\{cap}\NonPackaged"), "Value").is_none_or(|v| !v.eq_ignore_ascii_case("Deny"))
}

pub fn set_consent_desktop(cap: &str, on: bool) -> bool {
    set_str(HKCU, &format!(r"{CONSENT}\{cap}\NonPackaged"), "Value", if on { "Allow" } else { "Deny" })
}

/// General privacy switches: (name, registry key, value, on when the value is 1).
pub const PRIVACY: [(&str, &str, &str, bool); 4] = [
    (
        "Let apps show me personalised ads by using my advertising ID",
        r"Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo",
        "Enabled",
        true,
    ),
    (
        "Let websites show me local content by using my language list",
        r"Control Panel\International\User Profile",
        "HttpAcceptLanguageOptOut",
        false,
    ),
    ("Let Windows improve Start and search by tracking app launches", ADV, "Start_TrackProgs", true),
    (
        "Tailored experiences from diagnostic data",
        r"Software\Microsoft\Windows\CurrentVersion\Privacy",
        "TailoredExperiencesWithDiagnosticDataEnabled",
        true,
    ),
];

pub fn privacy_flag(i: usize) -> bool {
    let (_, k, v, on1) = PRIVACY[i];
    let raw = reg_dword(HKCU, k, v).unwrap_or(if on1 { 1 } else { 0 });
    (raw != 0) == on1
}

pub fn set_privacy_flag(i: usize, on: bool) {
    let (_, k, v, on1) = PRIVACY[i];
    set_dword(HKCU, k, v, (on == on1) as u32);
}

/// Windows Security as it stands: the antivirus, real-time protection, the firewall for each network kind and the
/// last quick scan. Blocking. (key, name, detail, on)
pub fn security() -> Vec<Entry> {
    let rows = ps_rows(
        "$a=(Get-CimInstance -Namespace root/SecurityCenter2 -ClassName AntiVirusProduct -ErrorAction SilentlyContinue | ForEach-Object {$_.displayName}) -join ', '; \"av`t$a\"; \
         Get-NetFirewallProfile -ErrorAction SilentlyContinue | ForEach-Object { \"fw`t$($_.Name)`t$($_.Enabled)\" }; \
         $m=Get-MpComputerStatus -ErrorAction SilentlyContinue; if($m){ \"rt`t$($m.RealTimeProtectionEnabled)\"; \"scan`t$($m.QuickScanEndTime)\"; \"sig`t$($m.AntivirusSignatureLastUpdated)\" }",
    );
    let mut out = Vec::new();
    for r in rows {
        match r.first().map(|s| s.as_str()) {
            Some("av") => out.push(Entry {
                key: "av".into(),
                name: "Virus protection".into(),
                detail: r.get(1).cloned().filter(|s| !s.is_empty()).unwrap_or_else(|| "None found".into()),
                ..Default::default()
            }),
            Some("fw") if r.len() >= 3 => out.push(Entry {
                key: format!("fw:{}", r[1]),
                name: format!("{} network firewall", r[1]),
                on: Some(r[2].eq_ignore_ascii_case("True")),
                ..Default::default()
            }),
            Some("rt") if r.len() >= 2 => out.push(Entry {
                key: "rt".into(),
                name: "Real-time protection".into(),
                detail: if r[1].eq_ignore_ascii_case("True") { "On".into() } else { "Off".into() },
                ..Default::default()
            }),
            Some("scan") => out.push(Entry {
                key: "scan".into(),
                name: "Last quick scan".into(),
                detail: r.get(1).cloned().filter(|s| !s.is_empty()).unwrap_or_else(|| "Never".into()),
                ..Default::default()
            }),
            Some("sig") => out.push(Entry {
                key: "sig".into(),
                name: "Protection updated".into(),
                detail: r.get(1).cloned().unwrap_or_default(),
                ..Default::default()
            }),
            _ => {}
        }
    }
    out
}

/// Turn the firewall for a kind of network ("Domain", "Private", "Public") on or off (asks for consent).
pub fn set_firewall(profile: &str, on: bool) -> bool {
    admin_ps(&format!(
        "Set-NetFirewallProfile -Profile {} -Enabled {}",
        psq(profile),
        if on { "True" } else { "False" }
    )) == Some(0)
}

fn mpcmd() -> String {
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    format!(r"{pf}\Windows Defender\MpCmdRun.exe")
}

/// A quick virus scan with Microsoft Defender. Blocking (minutes).
pub fn quick_scan() -> bool {
    run_ok(&mpcmd(), &["-Scan", "-ScanType", "1"])
}

/// Fetch Defender's newest protection. Blocking.
pub fn update_protection() -> bool {
    run_ok(&mpcmd(), &["-SignatureUpdate"])
}

const DEVMODE_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock";

pub fn developer_mode() -> bool {
    reg_dword(HKLM, DEVMODE_KEY, "AllowDevelopmentWithoutDevLicense") == Some(1)
}

pub fn set_developer_mode(on: bool) -> bool {
    let args =
        format!(r#"add "HKLM\{DEVMODE_KEY}" /v AllowDevelopmentWithoutDevLicense /t REG_DWORD /d {} /f"#, on as u32);
    admin("reg.exe", &args, true) == Some(0)
}

// -- users ----------------------------------------------------------------------------------------------------------

pub fn is_admin() -> bool {
    unsafe { windows::Win32::UI::Shell::IsUserAnAdmin().as_bool() }
}

/// The other accounts on this PC. Blocking.
pub fn users() -> Vec<Entry> {
    ps_rows("Get-LocalUser | Where-Object Enabled | ForEach-Object { \"$($_.Name)`t$($_.FullName)`t$($_.LastLogon)\" }")
        .into_iter()
        .filter(|r| !r.is_empty())
        .map(|r| Entry {
            key: r[0].clone(),
            name: r.get(1).filter(|s| !s.is_empty()).cloned().unwrap_or_else(|| r[0].clone()),
            detail: r.get(2).cloned().unwrap_or_default(),
            ..Default::default()
        })
        .collect()
}

pub fn lock() {
    let _ = run("rundll32.exe", &["user32.dll,LockWorkStation"]);
}

pub fn sign_out() {
    let _ = run("shutdown.exe", &["/l"]);
}

pub fn restart() {
    let _ = run("shutdown.exe", &["/r", "/t", "0"]);
}

// -- Windows Update -------------------------------------------------------------------------------------------------

/// The updates waiting: name, n = size in bytes. Blocking (it can take a minute).
pub fn updates() -> Result<Vec<Entry>, String> {
    let out = ps(
        "try { $s=New-Object -ComObject Microsoft.Update.Session; $r=$s.CreateUpdateSearcher().Search(\"IsInstalled=0 and IsHidden=0 and Type='Software'\"); \
         foreach($u in $r.Updates){ \"u`t$($u.Title)`t$($u.MaxDownloadSize)\" }; 'done' } catch { \"err`t$($_.Exception.Message)\" }",
    );
    let mut v = Vec::new();
    for l in out.lines() {
        let r: Vec<&str> = l.trim_end_matches('\r').split('\t').collect();
        match r.first() {
            Some(&"u") if r.len() >= 3 => v.push(Entry {
                key: r[1].into(),
                name: r[1].into(),
                n: r[2].trim().parse().unwrap_or(0),
                ..Default::default()
            }),
            Some(&"err") => return Err(r.get(1).unwrap_or(&"Windows Update didn't answer").to_string()),
            _ => {}
        }
    }
    if !out.contains("done") {
        return Err("Windows Update didn't answer".into());
    }
    Ok(v)
}

/// Download and install every waiting update (asks for consent). 0 done, 3010 done and a restart is needed.
pub fn install_updates() -> Option<u32> {
    admin_ps(
        "$s=New-Object -ComObject Microsoft.Update.Session; $r=$s.CreateUpdateSearcher().Search(\"IsInstalled=0 and IsHidden=0 and Type='Software'\"); \
         if($r.Updates.Count -eq 0){ exit 0 }; $c=New-Object -ComObject Microsoft.Update.UpdateColl; \
         foreach($u in $r.Updates){ if(-not $u.EulaAccepted){ $u.AcceptEula() }; [void]$c.Add($u) }; \
         $d=$s.CreateUpdateDownloader(); $d.Updates=$c; [void]$d.Download(); \
         $i=$s.CreateUpdateInstaller(); $i.Updates=$c; $x=$i.Install(); if($x.RebootRequired){ exit 3010 }; exit 0",
    )
}

/// What was installed lately: name, detail = date, on = it worked. Blocking.
pub fn update_history() -> Vec<Entry> {
    ps_rows(
        "$s=New-Object -ComObject Microsoft.Update.Session; $q=$s.CreateUpdateSearcher(); $n=$q.GetTotalHistoryCount(); \
         if($n -gt 0){ $q.QueryHistory(0,[Math]::Min($n,40)) | Where-Object { $_.Title } | ForEach-Object { \"$($_.Title)`t$($_.Date.ToString('d MMM yyyy'))`t$($_.ResultCode)\" } }",
    )
    .into_iter()
    .filter(|r| r.len() >= 3)
    .map(|r| Entry {
        key: r[0].clone(),
        name: r[0].clone(),
        detail: r[1].clone(),
        on: Some(r[2] == "2" || r[2] == "3"),
        ..Default::default()
    })
    .collect()
}

/// Windows wants a restart to finish updating.
pub fn restart_pending() -> bool {
    !subkeys(HKLM, r"SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired").is_empty()
        || open_key(HKLM, r"SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired", false)
            .is_some()
}

// -- keyboard, mouse, trackpad --------------------------------------------------------------------------------------

const INPUT: &str = r"Software\Microsoft\Input\Settings";

pub fn text_suggestions() -> bool {
    flag(HKCU, INPUT, "EnableHwkbTextPrediction", false)
}

pub fn set_text_suggestions(on: bool) {
    set_flag(HKCU, INPUT, "EnableHwkbTextPrediction", on);
}

pub fn autocorrect() -> bool {
    flag(HKCU, INPUT, "EnableHwkbAutocorrection", false)
}

pub fn set_autocorrect(on: bool) {
    set_flag(HKCU, INPUT, "EnableHwkbAutocorrection", on);
}

/// The input languages, in order. Blocking.
pub fn languages() -> Vec<Entry> {
    ps_rows("Get-WinUserLanguageList | ForEach-Object { \"$($_.LanguageTag)`t$($_.LocalizedName)\" }")
        .into_iter()
        .filter(|r| r.len() >= 2)
        .map(|r| Entry { key: r[0].clone(), name: r[1].clone(), detail: r[0].clone(), ..Default::default() })
        .collect()
}

pub fn double_click_ms() -> u32 {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() }
}

pub fn set_double_click_ms(ms: u32) {
    spi(0x0020, ms.clamp(200, 900), std::ptr::null_mut(), true);
}

/// The pointer's size: 1 (normal) to 15.
pub fn pointer_size() -> u32 {
    reg_dword(HKCU, r"Control Panel\Cursors", "CursorBaseSize").map_or(1, |px| ((px.max(32) - 32) / 16 + 1).min(15))
}

pub fn set_pointer_size(n: u32) {
    let px = 32 + (n.clamp(1, 15) - 1) * 16;
    set_dword(HKCU, r"Control Panel\Cursors", "CursorBaseSize", px);
    set_dword(HKCU, r"Software\Microsoft\Accessibility", "CursorSize", n.clamp(1, 15));
    // SPI_SETCURSORS: Windows loads the pointers again at the new size
    spi(0x0057, 0, std::ptr::null_mut(), true);
}

const PTP: &str = r"Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad";

/// A gesture setting of the touchpad (a number from a small list, see the Trackpad page).
pub fn gesture(name: &str, default: u32) -> u32 {
    reg_dword(HKCU, PTP, name).unwrap_or(default)
}

pub fn set_gesture(name: &str, v: u32) -> bool {
    set_dword(HKCU, PTP, name, v)
}

// -- accessibility --------------------------------------------------------------------------------------------------

/// Text size in percent (100–225).
pub fn text_scale() -> u32 {
    reg_dword(HKCU, r"Software\Microsoft\Accessibility", "TextScaleFactor").unwrap_or(100).clamp(100, 225)
}

pub fn set_text_scale(pct: u32) {
    set_dword(HKCU, r"Software\Microsoft\Accessibility", "TextScaleFactor", pct.clamp(100, 225));
    broadcast("");
}

pub fn caret_width() -> u32 {
    spi_u32(0x2006).max(1)
}

pub fn set_caret_width(px: u32) {
    spi(0x2007, 0, px.clamp(1, 20) as usize as *mut std::ffi::c_void, true);
}

#[repr(C)]
struct Flags2 {
    cb: u32,
    flags: u32,
}

#[repr(C)]
struct Filter {
    cb: u32,
    flags: u32,
    wait: u32,
    delay: u32,
    repeat: u32,
    bounce: u32,
}

/// Sticky keys (0), filter keys (1) or toggle keys (2): on or off.
pub fn keys_help(which: u8) -> bool {
    match which {
        1 => {
            let mut f = Filter { cb: 24, flags: 0, wait: 0, delay: 0, repeat: 0, bounce: 0 };
            spi(0x0032, 24, &mut f as *mut Filter as _, false);
            f.flags & 1 != 0
        }
        _ => {
            let mut f = Flags2 { cb: 8, flags: 0 };
            spi(if which == 0 { 0x003A } else { 0x0034 }, 8, &mut f as *mut Flags2 as _, false);
            f.flags & 1 != 0
        }
    }
}

pub fn set_keys_help(which: u8, on: bool) {
    match which {
        1 => {
            let mut f = Filter { cb: 24, flags: 0, wait: 0, delay: 0, repeat: 0, bounce: 0 };
            spi(0x0032, 24, &mut f as *mut Filter as _, false);
            f.flags = if on { f.flags | 1 } else { f.flags & !1 };
            spi(0x0033, 24, &mut f as *mut Filter as _, true);
        }
        _ => {
            let mut f = Flags2 { cb: 8, flags: 0 };
            spi(if which == 0 { 0x003A } else { 0x0034 }, 8, &mut f as *mut Flags2 as _, false);
            f.flags = if on { f.flags | 1 } else { f.flags & !1 };
            spi(if which == 0 { 0x003B } else { 0x0035 }, 8, &mut f as *mut Flags2 as _, true);
        }
    }
}

#[repr(C)]
struct HighContrast {
    cb: u32,
    flags: u32,
    scheme: *mut u16,
}

pub fn high_contrast() -> bool {
    let mut h = HighContrast { cb: std::mem::size_of::<HighContrast>() as u32, flags: 0, scheme: std::ptr::null_mut() };
    spi(0x0042, h.cb, &mut h as *mut HighContrast as _, false);
    h.flags & 1 != 0
}

pub fn set_high_contrast(on: bool) {
    let mut h = HighContrast { cb: std::mem::size_of::<HighContrast>() as u32, flags: 0, scheme: std::ptr::null_mut() };
    spi(0x0042, h.cb, &mut h as *mut HighContrast as _, false);
    h.flags = if on { h.flags | 1 } else { h.flags & !1 };
    h.scheme = std::ptr::null_mut();
    spi(0x0043, h.cb, &mut h as *mut HighContrast as _, true);
}

/// Start or stop one of Windows' helpers ("magnify.exe", "narrator.exe", "osk.exe").
pub fn set_helper(exe: &str, on: bool) {
    if on {
        let _ = shell(exe, "");
    } else {
        let _ = run("taskkill.exe", &["/im", exe]);
    }
}

// -- storage --------------------------------------------------------------------------------------------------------

const SENSE: &str = r"Software\Microsoft\Windows\CurrentVersion\StorageSense\Parameters\StoragePolicy";

pub fn storage_sense() -> bool {
    reg_dword(HKCU, SENSE, "01") == Some(1)
}

pub fn set_storage_sense(on: bool) {
    set_dword(HKCU, SENSE, "01", on as u32);
}

/// The Recycle Bin: (bytes, items).
pub fn bin() -> (u64, u64) {
    use windows::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
    let mut i = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    if unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut i) }.is_ok() {
        (i.i64Size.max(0) as u64, i.i64NumItems.max(0) as u64)
    } else {
        (0, 0)
    }
}

pub fn empty_bin(owner: HWND) -> bool {
    use windows::Win32::UI::Shell::{SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND};
    unsafe {
        SHEmptyRecycleBinW(Some(owner), PCWSTR::null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND)
    }
    .is_ok()
}

fn dir_size(p: &std::path::Path, depth: u32) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    let mut n = 0u64;
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            if depth < 12 && !m.file_type().is_symlink() {
                n += dir_size(&e.path(), depth + 1);
            }
        } else {
            n += m.len();
        }
    }
    n
}

/// The temporary files' size. Blocking.
pub fn temp_size() -> u64 {
    dir_size(&std::env::temp_dir(), 0)
}

/// The Downloads folder's size. Blocking.
pub fn downloads_size() -> u64 {
    std::env::var("USERPROFILE").map(|h| dir_size(&std::path::Path::new(&h).join("Downloads"), 0)).unwrap_or(0)
}

/// Delete the temporary files that nothing is using; how much was freed. Blocking.
pub fn clean_temp() -> u64 {
    fn go(p: &std::path::Path, depth: u32) -> u64 {
        let Ok(rd) = std::fs::read_dir(p) else { return 0 };
        let mut freed = 0u64;
        for e in rd.flatten() {
            let path = e.path();
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                if depth < 12 && !m.file_type().is_symlink() {
                    freed += go(&path, depth + 1);
                    let _ = std::fs::remove_dir(&path);
                }
            } else if std::fs::remove_file(&path).is_ok() {
                freed += m.len();
            }
        }
        freed
    }
    go(&std::env::temp_dir(), 0)
}

// -- apps -----------------------------------------------------------------------------------------------------------

/// The apps installed: name, detail = publisher and version, n = size in bytes, path = its icon's file, key = the
/// command that removes it. Blocking.
pub fn installed() -> Vec<Entry> {
    let mut v: Vec<Entry> = Vec::new();
    for (root, key, wow) in [
        (HKLM, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", false),
        (HKLM, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall", true),
        (HKCU, r"Software\Microsoft\Windows\CurrentVersion\Uninstall", false),
    ] {
        let _ = wow;
        for sk in subkeys(root, key) {
            let k = format!(r"{key}\{sk}");
            let Some(name) = reg_str(root, &k, "DisplayName").filter(|n| !n.trim().is_empty()) else { continue };
            if reg_dword(root, &k, "SystemComponent") == Some(1) || reg_str(root, &k, "ParentKeyName").is_some() {
                continue;
            }
            let Some(un) = reg_str(root, &k, "UninstallString") else { continue };
            if v.iter().any(|e| e.name == name) {
                continue;
            }
            let publ = reg_str(root, &k, "Publisher").unwrap_or_default();
            let ver = reg_str(root, &k, "DisplayVersion").unwrap_or_default();
            let size = reg_dword(root, &k, "EstimatedSize").unwrap_or(0) as i64 * 1024;
            let icon = reg_str(root, &k, "DisplayIcon").unwrap_or_default();
            let icon = icon.split(',').next().unwrap_or("").trim().trim_matches('"').to_string();
            let detail = match (publ.is_empty(), ver.is_empty()) {
                (false, false) => format!("{publ} · {ver}"),
                (false, true) => publ,
                (true, false) => ver,
                _ => String::new(),
            };
            v.push(Entry { key: un, name, detail, n: size, on: None, path: icon });
        }
    }
    v.sort_by_key(|e| e.name.to_lowercase());
    v
}

/// Start an app's uninstaller (it asks for consent itself if it needs to).
pub fn uninstall(cmd: &str) -> bool {
    let (exe, args) = split_cmd(cmd);
    shell(&exe, &args)
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";

/// The apps that open when you sign in (Login Items): key = "hkcu:" / "hklm:" / "folder:" and its name, on = it
/// opens, path = its command (for its icon), detail = where it is kept.
pub fn login_items() -> Vec<Entry> {
    let mut v = Vec::new();
    for (root, tag, who) in [(HKCU, "hkcu", "This user"), (HKLM, "hklm", "Everyone")] {
        for (n, _) in value_names(root, RUN) {
            if n.is_empty() {
                continue;
            }
            let cmd = reg_str(root, RUN, &n).unwrap_or_default();
            let state = reg_bin(root, &format!(r"{APPROVED}\Run"), &n);
            let on = state.is_none_or(|b| b.first().is_none_or(|x| x % 2 == 0));
            let (exe, _) = split_cmd(&cmd);
            v.push(Entry {
                key: format!("{tag}:{n}"),
                name: n.clone(),
                detail: who.into(),
                on: Some(on),
                path: exe,
                n: 0,
            });
        }
    }
    // shortcuts in the Startup folder
    if let Ok(appdata) = std::env::var("APPDATA") {
        let dir = std::path::Path::new(&appdata).join(r"Microsoft\Windows\Start Menu\Programs\Startup");
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let file = e.file_name().to_string_lossy().to_string();
                if file.eq_ignore_ascii_case("desktop.ini") {
                    continue;
                }
                let state = reg_bin(HKCU, &format!(r"{APPROVED}\StartupFolder"), &file);
                let on = state.is_none_or(|b| b.first().is_none_or(|x| x % 2 == 0));
                let name = file.trim_end_matches(".lnk").to_string();
                v.push(Entry {
                    key: format!("folder:{file}"),
                    name,
                    detail: "Startup folder".into(),
                    on: Some(on),
                    path: e.path().to_string_lossy().to_string(),
                    n: 0,
                });
            }
        }
    }
    v.sort_by_key(|e| e.name.to_lowercase());
    v
}

/// Let a login item open at sign in, or not (for everyone's items Windows asks for consent).
pub fn set_login_item(key: &str, on: bool) -> bool {
    let mut data = vec![if on { 2u8 } else { 3u8 }];
    data.extend_from_slice(&[0u8; 11]);
    if let Some(n) = key.strip_prefix("hkcu:") {
        set_bin(HKCU, &format!(r"{APPROVED}\Run"), n, &data)
    } else if let Some(n) = key.strip_prefix("folder:") {
        set_bin(HKCU, &format!(r"{APPROVED}\StartupFolder"), n, &data)
    } else if let Some(n) = key.strip_prefix("hklm:") {
        let hex: String = data.iter().map(|b| format!("{b:02x}")).collect();
        let args = format!(r#"add "HKLM\{APPROVED}\Run" /v "{n}" /t REG_BINARY /d {hex} /f"#);
        admin("reg.exe", &args, true) == Some(0)
    } else {
        false
    }
}

/// What opens each common kind of file and link now: key = the extension or the link kind, name = what it is,
/// detail = the app.
pub fn default_apps() -> Vec<Entry> {
    use windows::Win32::UI::Shell::{AssocQueryStringW, ASSOCF_NONE, ASSOCSTR_FRIENDLYAPPNAME};
    let kinds = [
        ("http", "Web browser"),
        ("mailto", "Email"),
        (".pdf", "PDF documents"),
        (".jpg", "Photos"),
        (".png", "Pictures (PNG)"),
        (".mp4", "Videos"),
        (".mp3", "Music"),
        (".txt", "Text files"),
        (".zip", "Zip archives"),
        (".html", "Web pages"),
    ];
    kinds
        .iter()
        .map(|(k, what)| {
            let kw = wide(k);
            let mut buf = [0u16; 260];
            let mut n = buf.len() as u32;
            let r = unsafe {
                AssocQueryStringW(
                    ASSOCF_NONE,
                    ASSOCSTR_FRIENDLYAPPNAME,
                    PCWSTR(kw.as_ptr()),
                    PCWSTR::null(),
                    Some(windows::core::PWSTR(buf.as_mut_ptr())),
                    &mut n,
                )
            };
            let app = if r.is_ok() {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
                String::from_utf16_lossy(&buf[..end])
            } else {
                "Not set".into()
            };
            Entry { key: k.to_string(), name: what.to_string(), detail: app, ..Default::default() }
        })
        .collect()
}

/// Windows' own "open with" chooser for a kind of file or link: the only way Windows lets an app change a default
/// (it keeps the choice safe from apps that would take it over).
pub fn choose_default(owner: HWND, kind: &str) {
    use windows::Win32::UI::Shell::{SHOpenWithDialog, OPENASINFO, OPEN_AS_INFO_FLAGS};
    let file = if kind.starts_with('.') { format!("file{kind}") } else { kind.to_string() };
    let fw = wide(&file);
    // allow registration, register the extension, force it; a link kind is a URL protocol
    let flags = 0x1 | 0x2 | 0x8 | if kind.starts_with('.') { 0 } else { 0x40 };
    let info =
        OPENASINFO { pcszFile: PCWSTR(fw.as_ptr()), pcszClass: PCWSTR::null(), oaifInFlags: OPEN_AS_INFO_FLAGS(flags) };
    unsafe {
        let _ = SHOpenWithDialog(Some(owner), &info);
    }
}

// -- date and time --------------------------------------------------------------------------------------------------

/// The time zones: key = Windows' id, name = how it is shown. Blocking.
pub fn time_zones() -> Vec<Entry> {
    let out = run("tzutil.exe", &["/l"]).unwrap_or_default();
    let lines: Vec<&str> = out.lines().map(|l| l.trim()).collect();
    let mut v = Vec::new();
    let mut i = 0;
    while i + 1 < lines.len() {
        if lines[i].is_empty() {
            i += 1;
            continue;
        }
        v.push(Entry { key: lines[i + 1].to_string(), name: lines[i].to_string(), ..Default::default() });
        i += 2;
    }
    v
}

pub fn time_zone() -> String {
    // (from the registry: cheap enough to read at each drawing)
    reg_str(HKLM, r"SYSTEM\CurrentControlSet\Control\TimeZoneInformation", "TimeZoneKeyName").unwrap_or_default()
}

pub fn set_time_zone(id: &str) -> bool {
    run_ok("tzutil.exe", &["/s", id])
}

const INTL: &str = r"Control Panel\International";

pub fn clock_24h() -> bool {
    reg_str(HKCU, INTL, "sShortTime").is_some_and(|f| f.contains('H'))
}

pub fn set_clock_24h(on: bool) {
    if on {
        set_str(HKCU, INTL, "sShortTime", "HH:mm");
        set_str(HKCU, INTL, "sTimeFormat", "HH:mm:ss");
    } else {
        set_str(HKCU, INTL, "sShortTime", "h:mm tt");
        set_str(HKCU, INTL, "sTimeFormat", "h:mm:ss tt");
    }
    broadcast("intl");
}

/// Ask the time server for the right time now (asks for consent).
pub fn sync_time() -> bool {
    admin("w32tm.exe", "/resync /force", true) == Some(0)
}

/// The region's format (its name).
pub fn region() -> String {
    reg_str(HKCU, INTL, "LocaleName").unwrap_or_default()
}

// -- this PC --------------------------------------------------------------------------------------------------------

/// The maker, the model and the firmware's version.
pub fn hardware() -> (String, String, String) {
    let k = r"HARDWARE\DESCRIPTION\System\BIOS";
    (
        reg_str(HKLM, k, "SystemManufacturer").unwrap_or_default(),
        reg_str(HKLM, k, "SystemProductName").unwrap_or_default(),
        reg_str(HKLM, k, "BIOSVersion").unwrap_or_default(),
    )
}

/// Give the PC a new name (asks for consent; it takes effect after a restart).
pub fn rename_pc(name: &str) -> bool {
    admin_ps(&format!("Rename-Computer -NewName {} -Force -ErrorAction Stop", psq(name))) == Some(0)
}

/// A size in bytes for people ("1.2 GB").
pub fn size(b: u64) -> String {
    let b = b as f64;
    if b >= 1e12 {
        format!("{:.2} TB", b / 1e12)
    } else if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} KB", b / 1e3)
    } else if b > 0.0 {
        format!("{b:.0} bytes")
    } else {
        "Zero KB".into()
    }
}
