//! p590: Windows' own settings, read and changed from Dynamic Notch's Settings window (as the Windows Settings app
//! does it): the touchpad, the mouse, the keyboard, light or dark, transparency, the wallpaper, motion, power and
//! sleep, and what the PC is (its name, Windows, the processor, memory, drives, battery).
//!
//! Everything here is read when a page opens or a control is used: nothing runs in the background.

use std::ffi::c_void;

use windows::core::{w, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Registry::{
    RegGetValueW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_DWORD, REG_SZ, RRF_RT_REG_DWORD,
    RRF_RT_REG_SZ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SendMessageTimeoutW, SystemParametersInfoW, HWND_BROADCAST, SMTO_ABORTIFHUNG, SM_SWAPBUTTON,
    SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    WM_SETTINGCHANGE,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn spi_get(action: u32, data: *mut c_void, ui: u32) -> bool {
    unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(action),
            ui,
            Some(data),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    }
}

/// Set a system parameter, keep it (the user's profile) and tell the other programs.
fn spi_set(action: u32, ui: u32, data: *mut c_void) -> bool {
    unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(action),
            ui,
            Some(data),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
        .is_ok()
    }
}

fn reg_dword(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut v = 0u32;
    let mut n = 4u32;
    let r =
        unsafe { RegGetValueW(root, key, name, RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as _), Some(&mut n)) };
    (r.0 == 0).then_some(v)
}

/// p621: Windows' "Animate windows when minimizing and maximizing", as it is written in the user's settings.
pub fn windows_move() -> Option<bool> {
    let v = reg_str(HKEY_CURRENT_USER, w!(r"Control Panel\Desktop\WindowMetrics"), w!("MinAnimate"))?;
    Some(v.trim() != "0")
}

fn reg_set_dword(root: HKEY, key: PCWSTR, name: PCWSTR, v: u32) -> bool {
    unsafe { RegSetKeyValueW(root, key, name, REG_DWORD.0, Some(&v as *const u32 as _), 4) }.0 == 0
}

fn reg_str(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buf = vec![0u16; 512];
    let mut n = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(root, key, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut n)) };
    if r.0 != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn reg_set_str(root: HKEY, key: PCWSTR, name: PCWSTR, v: &str) -> bool {
    let w = wide(v);
    unsafe { RegSetKeyValueW(root, key, name, REG_SZ.0, Some(w.as_ptr() as _), (w.len() * 2) as u32) }.0 == 0
}

/// Tell every window that a setting changed (`what` names it, as Windows' own Settings app does).
fn broadcast(what: PCWSTR) {
    unsafe {
        let mut res = 0usize;
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(what.0 as isize),
            SMTO_ABORTIFHUNG,
            300,
            Some(&mut res),
        );
    }
}

// -- the touchpad ---------------------------------------------------------------------------------------------------

/// Windows 11's touchpad settings (TOUCHPAD_PARAMETERS, version 1: eleven 32-bit words). The user's choices are bits of
/// the fifth word: tap (bit 2), tap and drag (3), two-finger tap (4), right-click zone (5), pan (7), zoom (8) and the
/// reversed scroll direction (9); then the sensitivity (word 5) and the cursor speed (word 6, 0 - 20). Older Windows: only the scroll
/// direction, through the registry (it takes effect at the next sign-in there).
#[derive(Clone, Copy, Default)]
pub struct Touchpad {
    words: [u32; 11],
}

const SPI_GETTOUCHPADPARAMETERS: u32 = 0x00AE;
const SPI_SETTOUCHPADPARAMETERS: u32 = 0x00AF;

impl Touchpad {
    /// The touchpad's settings, when this Windows can say them (Windows 11 24H2 and later) and there is a touchpad.
    pub fn read() -> Option<Self> {
        let mut t = Touchpad::default();
        t.words[0] = 1;
        if !spi_get(SPI_GETTOUCHPADPARAMETERS, t.words.as_mut_ptr() as _, 44) {
            return None;
        }
        // (word 3, bit 0: a touchpad is there)
        (t.words[3] & 1 != 0).then_some(t)
    }

    fn bit(&self, b: u32) -> bool {
        self.words[4] & (1 << b) != 0
    }

    fn set_bit(&mut self, b: u32, on: bool) {
        if on {
            self.words[4] |= 1 << b;
        } else {
            self.words[4] &= !(1 << b);
        }
    }

    pub fn tap(&self) -> bool {
        self.bit(2)
    }
    pub fn tap_drag(&self) -> bool {
        self.bit(3)
    }
    pub fn two_finger_tap(&self) -> bool {
        self.bit(4)
    }
    pub fn zoom(&self) -> bool {
        self.bit(8)
    }
    pub fn pan(&self) -> bool {
        self.bit(7)
    }
    /// "Natural" scrolling (the content follows the fingers, as on a Mac): Windows calls the other way "reversed".
    /// Windows' own default for touchpads is "down motion scrolls up", which is the natural way.
    pub fn natural(&self) -> bool {
        !self.bit(9)
    }
    pub fn speed(&self) -> u32 {
        self.words[6].min(20)
    }
    pub fn sensitivity(&self) -> u32 {
        self.words[5]
    }

    /// Change one of the user's choices and hand them to Windows (it applies them at once).
    pub fn apply(mut self, change: impl FnOnce(&mut Touchpad)) -> Option<Touchpad> {
        change(&mut self);
        self.words[0] = 1;
        spi_set(SPI_SETTOUCHPADPARAMETERS, 44, self.words.as_mut_ptr() as _).then_some(self)
    }

    pub fn set_tap(&mut self, on: bool) {
        self.set_bit(2, on)
    }
    pub fn set_tap_drag(&mut self, on: bool) {
        self.set_bit(3, on)
    }
    pub fn set_two_finger_tap(&mut self, on: bool) {
        self.set_bit(4, on)
    }
    pub fn set_zoom(&mut self, on: bool) {
        self.set_bit(8, on)
    }
    pub fn set_pan(&mut self, on: bool) {
        self.set_bit(7, on)
    }
    pub fn set_natural(&mut self, on: bool) {
        self.set_bit(9, !on)
    }
    pub fn set_speed(&mut self, v: u32) {
        self.words[6] = v.min(20);
    }
    pub fn set_sensitivity(&mut self, v: u32) {
        self.words[5] = v.min(4);
    }
}

const PTP: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\PrecisionTouchPad");

/// Older Windows: natural scrolling as the registry keeps it (Windows' default, 0xFFFFFFFF, is "down motion scrolls
/// up", the natural way); None when there is no precision touchpad.
pub fn natural_reg() -> Option<bool> {
    reg_dword(HKEY_CURRENT_USER, PTP, w!("ScrollDirection")).map(|v| v != 0)
}

pub fn set_natural_reg(on: bool) -> bool {
    reg_set_dword(HKEY_CURRENT_USER, PTP, w!("ScrollDirection"), if on { 0xFFFF_FFFF } else { 0 })
}

// -- the mouse and the keyboard -----------------------------------------------------------------------------------

/// The pointer speed (1 - 20, Windows' default 10).
pub fn mouse_speed() -> u32 {
    let mut v = 10u32;
    spi_get(0x0070, &mut v as *mut u32 as _, 0);
    v.clamp(1, 20)
}

pub fn set_mouse_speed(v: u32) {
    spi_set(0x0071, 0, v.clamp(1, 20) as usize as *mut c_void);
}

/// How many lines one notch of the wheel scrolls.
pub fn wheel_lines() -> u32 {
    let mut v = 3u32;
    spi_get(0x0068, &mut v as *mut u32 as _, 0);
    v
}

pub fn set_wheel_lines(v: u32) {
    spi_set(0x0069, v.clamp(1, 20), std::ptr::null_mut());
}

/// "Enhance pointer precision" (Windows' pointer acceleration).
pub fn mouse_accel() -> bool {
    let mut v = [0i32; 3];
    spi_get(0x0003, v.as_mut_ptr() as _, 0);
    v[2] != 0
}

pub fn set_mouse_accel(on: bool) {
    let mut v: [i32; 3] = if on { [6, 10, 1] } else { [0, 0, 0] };
    spi_set(0x0004, 0, v.as_mut_ptr() as _);
}

/// The right button is the main one.
pub fn buttons_swapped() -> bool {
    unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
}

pub fn set_buttons_swapped(on: bool) {
    // (kept in the profile too, so it stays after a restart)
    spi_set(0x0021, on as u32, std::ptr::null_mut());
}

/// How long a held key waits before it repeats (0 short - 3 long).
pub fn key_delay() -> u32 {
    let mut v = 1u32;
    spi_get(0x0016, &mut v as *mut u32 as _, 0);
    v.min(3)
}

pub fn set_key_delay(v: u32) {
    spi_set(0x0017, v.min(3), std::ptr::null_mut());
}

/// How fast a held key repeats (0 slow - 31 fast).
pub fn key_rate() -> u32 {
    let mut v = 31u32;
    spi_get(0x000A, &mut v as *mut u32 as _, 0);
    v.min(31)
}

pub fn set_key_rate(v: u32) {
    spi_set(0x000B, v.min(31), std::ptr::null_mut());
}

// -- light or dark, transparency, motion ----------------------------------------------------------------------------

const PERSONALIZE: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");

/// Windows' apps are light (else dark).
pub fn apps_light() -> bool {
    reg_dword(HKEY_CURRENT_USER, PERSONALIZE, w!("AppsUseLightTheme")).unwrap_or(1) != 0
}

thread_local! {
    /// The apps' light or dark, and when it was last asked (asked again at most every two seconds).
    static LIGHT: std::cell::Cell<Option<(bool, std::time::Instant)>> = const { std::cell::Cell::new(None) };
}

/// Windows is light now (asked of the registry at most every two seconds, so drawing stays cheap). p635: by the rule all of the app's windows
/// go by (`alerts::light_mode`): dark as soon as either of Windows' two settings says so.
pub fn light_now() -> bool {
    if let Some((v, at)) = LIGHT.with(|c| c.get()) {
        if at.elapsed().as_secs_f32() < 2.0 {
            return v;
        }
    }
    let v = crate::alerts::light_mode();
    LIGHT.with(|c| c.set(Some((v, std::time::Instant::now()))));
    v
}

/// Light or dark may have changed (Windows said so, or it was set here): ask again next time.
pub fn theme_changed() {
    LIGHT.with(|c| c.set(None));
}

/// Windows itself (the taskbar, Start) is light.
pub fn system_light() -> bool {
    reg_dword(HKEY_CURRENT_USER, PERSONALIZE, w!("SystemUsesLightTheme")).unwrap_or(0) != 0
}

/// Light or dark for Windows and its apps, as Windows' Settings app sets it.
pub fn set_light(apps: bool, system: bool) {
    reg_set_dword(HKEY_CURRENT_USER, PERSONALIZE, w!("AppsUseLightTheme"), apps as u32);
    reg_set_dword(HKEY_CURRENT_USER, PERSONALIZE, w!("SystemUsesLightTheme"), system as u32);
    broadcast(w!("ImmersiveColorSet"));
}

/// Windows' transparency effects.
pub fn transparency() -> bool {
    reg_dword(HKEY_CURRENT_USER, PERSONALIZE, w!("EnableTransparency")).unwrap_or(1) != 0
}

pub fn set_transparency(on: bool) {
    reg_set_dword(HKEY_CURRENT_USER, PERSONALIZE, w!("EnableTransparency"), on as u32);
    broadcast(w!("ImmersiveColorSet"));
}

/// Windows' animations ("Animation effects"; off is Reduce motion).
pub fn animations() -> bool {
    let mut v = 1i32;
    spi_get(0x1042, &mut v as *mut i32 as _, 0);
    v != 0
}

pub fn set_animations(on: bool) {
    spi_set(0x1043, 0, on as usize as *mut c_void);
}

/// How long the text cursor stays lit before it blinks, in milliseconds.
pub fn caret_blink() -> u32 {
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime() }
}

pub fn set_caret_blink(ms: u32) {
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetCaretBlinkTime(ms.clamp(200, 1200));
    }
    // (kept for the next sign-in too)
    reg_set_str(
        HKEY_CURRENT_USER,
        w!("Control Panel\\Desktop"),
        w!("CursorBlinkRate"),
        &ms.clamp(200, 1200).to_string(),
    );
}

// -- the wallpaper --------------------------------------------------------------------------------------------------

/// The desktop picture now (its full path; empty for a plain colour).
pub fn wallpaper() -> String {
    let mut buf = vec![0u16; 1024];
    spi_get(0x0073, buf.as_mut_ptr() as _, buf.len() as u32);
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16_lossy(&buf[..len])
}

/// How the picture fills the screen: Fill, Fit, Stretch, Tile, Centre or Span (Windows' own choices).
pub const FITS: [(&str, &str, &str); 6] = [
    ("Fill", "10", "0"),
    ("Fit", "6", "0"),
    ("Stretch", "2", "0"),
    ("Tile", "0", "1"),
    ("Centre", "0", "0"),
    ("Span", "22", "0"),
];

pub fn wallpaper_fit() -> usize {
    let style = reg_str(HKEY_CURRENT_USER, w!("Control Panel\\Desktop"), w!("WallpaperStyle")).unwrap_or_default();
    let tile = reg_str(HKEY_CURRENT_USER, w!("Control Panel\\Desktop"), w!("TileWallpaper")).unwrap_or_default();
    FITS.iter().position(|f| f.1 == style.trim() && f.2 == tile.trim()).unwrap_or(0)
}

/// Set the desktop picture (and how it fills the screen).
pub fn set_wallpaper(path: &str, fit: usize) -> bool {
    let f = FITS[fit.min(FITS.len() - 1)];
    reg_set_str(HKEY_CURRENT_USER, w!("Control Panel\\Desktop"), w!("WallpaperStyle"), f.1);
    reg_set_str(HKEY_CURRENT_USER, w!("Control Panel\\Desktop"), w!("TileWallpaper"), f.2);
    let mut p = wide(path);
    spi_set(0x0014, 0, p.as_mut_ptr() as _)
}

/// Pick a picture for the desktop.
pub fn pick_picture(owner: HWND) -> Option<String> {
    crate::dock::pick_image(owner)
}

// -- power and sleep ------------------------------------------------------------------------------------------------

const SUB_VIDEO: GUID = GUID::from_u128(0x7516b95f_f776_4464_8c53_06167f40cc99);
const VIDEO_IDLE: GUID = GUID::from_u128(0x3c0bc021_c8a8_4e07_a973_6b14cbcb2b7e);
const SUB_SLEEP: GUID = GUID::from_u128(0x238c9fa8_0aad_41ed_83f4_97be242c8f20);
const SLEEP_IDLE: GUID = GUID::from_u128(0x29f6c1db_86da_48c5_9fdb_f2b67b1f44da);

/// The power plan in use now.
fn scheme() -> Option<GUID> {
    use windows::Win32::System::Power::PowerGetActiveScheme;
    unsafe {
        let mut p: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut p).0 != 0 || p.is_null() {
            return None;
        }
        let g = *p;
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(p as _)));
        Some(g)
    }
}

/// After how many seconds of nothing the screen turns off (`ac`: plugged in, else on battery); 0 is never.
pub fn screen_off(ac: bool) -> Option<u32> {
    read_power(SUB_VIDEO, VIDEO_IDLE, ac)
}

/// After how many seconds of nothing the PC goes to sleep; 0 is never.
pub fn sleep_after(ac: bool) -> Option<u32> {
    read_power(SUB_SLEEP, SLEEP_IDLE, ac)
}

pub fn set_screen_off(ac: bool, secs: u32) {
    write_power(SUB_VIDEO, VIDEO_IDLE, ac, secs);
}

pub fn set_sleep_after(ac: bool, secs: u32) {
    write_power(SUB_SLEEP, SLEEP_IDLE, ac, secs);
}

fn read_power(sub: GUID, setting: GUID, ac: bool) -> Option<u32> {
    use windows::Win32::System::Power::{PowerReadACValueIndex, PowerReadDCValueIndex};
    let s = scheme()?;
    let mut v = 0u32;
    let ok = unsafe {
        if ac {
            PowerReadACValueIndex(None, Some(&s), Some(&sub), Some(&setting), &mut v).0 == 0
        } else {
            PowerReadDCValueIndex(None, Some(&s), Some(&sub), Some(&setting), &mut v) == 0
        }
    };
    ok.then_some(v)
}

fn write_power(sub: GUID, setting: GUID, ac: bool, v: u32) {
    use windows::Win32::System::Power::{PowerSetActiveScheme, PowerWriteACValueIndex, PowerWriteDCValueIndex};
    let Some(s) = scheme() else { return };
    unsafe {
        if ac {
            let _ = PowerWriteACValueIndex(None, &s, Some(&sub), Some(&setting), v);
        } else {
            let _ = PowerWriteDCValueIndex(None, &s, Some(&sub), Some(&setting), v);
        }
        // (the plan is set again so the change takes effect now)
        let _ = PowerSetActiveScheme(None, Some(&s));
    }
}

/// Windows 11's power mode: best power efficiency, balanced or best performance.
pub const MODES: [(&str, GUID); 3] = [
    ("Best power efficiency", GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a)),
    ("Balanced", GUID::from_u128(0x00000000_0000_0000_0000_000000000000)),
    ("Best performance", GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238)),
];

type GetOverlay = unsafe extern "system" fn(*mut GUID) -> u32;
type SetOverlay = unsafe extern "system" fn(GUID) -> u32;

fn powrprof(name: windows::core::PCSTR) -> Option<unsafe extern "system" fn() -> isize> {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        let m = LoadLibraryW(w!("powrprof.dll")).ok()?;
        GetProcAddress(m, name)
    }
}

/// Which of `MODES` is on now.
pub fn power_mode() -> Option<usize> {
    let f = powrprof(windows::core::s!("PowerGetEffectiveOverlayScheme"))?;
    let f: GetOverlay = unsafe { std::mem::transmute(f) };
    let mut g = GUID::zeroed();
    if unsafe { f(&mut g) } != 0 {
        return None;
    }
    Some(MODES.iter().position(|m| m.1 == g).unwrap_or(1))
}

pub fn set_power_mode(i: usize) -> bool {
    let Some(f) = powrprof(windows::core::s!("PowerSetActiveOverlayScheme")) else { return false };
    let f: SetOverlay = unsafe { std::mem::transmute(f) };
    unsafe { f(MODES[i.min(2)].1) == 0 }
}

/// The battery: (percent, plugged in, saver on), when there is one.
pub fn battery() -> Option<(u8, bool, bool)> {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    if s.BatteryFlag & 128 != 0 || s.BatteryLifePercent > 100 {
        return None;
    }
    Some((s.BatteryLifePercent, s.ACLineStatus == 1, s.SystemStatusFlag & 1 != 0))
}

// -- what the PC is -------------------------------------------------------------------------------------------------

/// About this PC (read once when the page opens).
#[derive(Clone, Default)]
pub struct About {
    pub name: String,
    pub windows: String,
    pub version: String,
    pub cpu: String,
    pub gpu: String,
    pub ram_gb: f32,
    pub uptime: String,
}

/// p617: which Windows this is (its build: 22000 and up is Windows 11), 0 when it does not say.
pub fn windows_build() -> u32 {
    let nt = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    reg_str(HKEY_LOCAL_MACHINE, nt, w!("CurrentBuild")).and_then(|b| b.trim().parse().ok()).unwrap_or(0)
}

pub fn about() -> About {
    use windows::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW};
    use windows::Win32::System::SystemInformation::{
        ComputerNamePhysicalDnsHostname, GetComputerNameExW, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
    };
    let nt = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let mut a = About::default();
    unsafe {
        let mut buf = vec![0u16; 256];
        let mut n = buf.len() as u32;
        if GetComputerNameExW(ComputerNamePhysicalDnsHostname, Some(PWSTR(buf.as_mut_ptr())), &mut n).is_ok() {
            a.name = String::from_utf16_lossy(&buf[..n as usize]);
        }
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if GlobalMemoryStatusEx(&mut m).is_ok() {
            a.ram_gb = m.ullTotalPhys as f32 / (1024.0 * 1024.0 * 1024.0);
        }
        let mut d = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if EnumDisplayDevicesW(PCWSTR::null(), 0, &mut d, 0).as_bool() {
            let len = d.DeviceString.iter().position(|&c| c == 0).unwrap_or(0);
            a.gpu = String::from_utf16_lossy(&d.DeviceString[..len]);
        }
        let mins = GetTickCount64() / 60_000;
        a.uptime = if mins >= 1440 {
            format!("{} days, {} hours", mins / 1440, (mins % 1440) / 60)
        } else {
            format!("{} hours, {} minutes", mins / 60, mins % 60)
        };
    }
    let build = reg_str(HKEY_LOCAL_MACHINE, nt, w!("CurrentBuild")).unwrap_or_default();
    let mut product = reg_str(HKEY_LOCAL_MACHINE, nt, w!("ProductName")).unwrap_or_else(|| "Windows".into());
    // (Windows 11 still calls itself "Windows 10" there: its build number says which it is)
    if build.parse::<u32>().unwrap_or(0) >= 22000 {
        product = product.replace("Windows 10", "Windows 11");
    }
    a.windows = product;
    let disp = reg_str(HKEY_LOCAL_MACHINE, nt, w!("DisplayVersion")).unwrap_or_default();
    a.version = if disp.is_empty() { format!("Build {build}") } else { format!("{disp} (build {build})") };
    a.cpu = reg_str(
        HKEY_LOCAL_MACHINE,
        w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"),
        w!("ProcessorNameString"),
    )
    .unwrap_or_default()
    .trim()
    .to_string();
    a
}

/// The PC's drives: (letter, name, used bytes, total bytes).
pub fn drives() -> Vec<(String, String, u64, u64)> {
    use windows::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
    };
    let mut out = Vec::new();
    let mut buf = vec![0u16; 256];
    let n = unsafe { GetLogicalDriveStringsW(Some(&mut buf)) } as usize;
    for root in String::from_utf16_lossy(&buf[..n.min(buf.len())]).split('\0').filter(|s| !s.is_empty()) {
        let w = wide(root);
        // (fixed and removable drives only: no network or CD drives, which can be slow to ask)
        let kind = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) };
        if kind != 2 && kind != 3 {
            continue;
        }
        let (mut free, mut total) = (0u64, 0u64);
        if unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), Some(&mut total), None) }.is_err()
            || total == 0
        {
            continue;
        }
        let mut name = vec![0u16; 128];
        let _ = unsafe { GetVolumeInformationW(PCWSTR(w.as_ptr()), Some(&mut name), None, None, None, None) };
        let len = name.iter().position(|&c| c == 0).unwrap_or(0);
        let mut label = String::from_utf16_lossy(&name[..len]);
        if label.is_empty() {
            label = if kind == 3 { "Local Disk".into() } else { "Removable Disk".into() };
        }
        out.push((root.trim_end_matches('\\').to_string(), label, total - free, total));
    }
    out
}
