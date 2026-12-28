//! What was copied: text, links, images and files, newest first. The clipboard module feeds it every
//! time something is copied (it never sees content that password managers mark as private), and the
//! launcher's clipboard mode reads it.
//!
//! p617: it is kept over restarts, updates and quitting: in the app's folder, locked by Windows for this Windows account only
//! (its data protection, as browsers use it for what they keep), a moment after something changed. The clipboard panel's menu
//! turns that off; what was kept is deleted then.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP};
use windows::Win32::UI::Shell::DROPFILES;

use crate::gfx::ImageData;
use crate::sys::clip;

/// How many things are kept.
const MAX_ITEMS: usize = 60;
/// An image bigger than this is listed but cannot be put back on the clipboard.
const MAX_IMAGE: usize = 24 * 1024 * 1024;
/// All the images together: the oldest ones lose their data first (their small picture stays).
const MAX_IMAGE_TOTAL: usize = 96 * 1024 * 1024;

#[derive(Clone, PartialEq)]
pub enum Content {
    Text(String),
    Files(Vec<String>),
    Image { w: u32, h: u32 },
}

struct Rec {
    id: u64,
    content: Content,
    /// When it was copied (seconds since 1970: it has to mean the same after a restart).
    at: u64,
    thumb: Option<ImageData>,
    /// An image as a BMP file (the clipboard's DIB with a 14-byte header in front).
    bmp: Option<Arc<Vec<u8>>>,
    /// Tells two images of the same size apart.
    sig: u64,
    /// Kept at the front (pinned), starred, and filed under a tab (0 none, 1 Work, 2 Personal).
    pinned: bool,
    fav: bool,
    /// The image is in a file of its own already (see `save_now`).
    filed: bool,
}

struct Store {
    recs: Vec<Rec>,
    next: u64,
}

static STORE: Mutex<Store> = Mutex::new(Store { recs: Vec::new(), next: 1 });

fn store() -> MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

/// One line of the history, as the launcher shows it.
pub struct Row {
    pub id: u64,
    /// 0 text, 1 link, 2 image, 3 files.
    pub code: u8,
    pub summary: String,
    pub age_secs: u64,
    pub thumb: Option<ImageData>,
    /// The words (the first 400 letters, line breaks kept) or the names of the files, one to a line.
    pub text: String,
    /// How many letters the text has, or how many files.
    pub chars: usize,
    /// The size of an image.
    pub dims: (u32, u32),
    pub pinned: bool,
    pub fav: bool,
}

fn fingerprint(b: &[u8]) -> u64 {
    // a few thousand bytes spread over the whole picture are enough to tell pictures apart
    let step = (b.len() / 4096).max(1);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ b.len() as u64;
    for &x in b.iter().step_by(step) {
        h = (h ^ x as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn file_name(p: &str) -> &str {
    p.rsplit(['\\', '/']).next().unwrap_or(p)
}

fn is_link(t: &str) -> bool {
    let t = t.trim();
    let l = t.to_ascii_lowercase();
    !t.contains(char::is_whitespace) && (l.starts_with("http://") || l.starts_with("https://") || l.starts_with("www."))
}

/// Something was copied. Returns its id (the old one when the same thing is copied again).
pub fn add(content: Content, bmp: Option<&[u8]>) -> u64 {
    let sig = match (&content, bmp) {
        (Content::Image { .. }, Some(b)) => fingerprint(b),
        _ => 0,
    };
    let mut s = store();
    if let Some(pos) = s.recs.iter().position(|r| r.content == content && r.sig == sig) {
        let mut r = s.recs.remove(pos);
        r.at = now();
        if r.bmp.is_none() {
            r.bmp = bmp.filter(|b| b.len() <= MAX_IMAGE).map(|b| Arc::new(b.to_vec()));
        }
        let id = r.id;
        s.recs.insert(0, r);
        drop(s);
        changed();
        return id;
    }
    let bmp = bmp.filter(|b| b.len() <= MAX_IMAGE).map(|b| Arc::new(b.to_vec()));
    let id = s.next;
    s.next += 1;
    s.recs.insert(0, Rec { id, content, at: now(), thumb: None, bmp, sig, pinned: false, fav: false, filed: false });
    // the oldest go first, but a pinned one stays
    while s.recs.len() > MAX_ITEMS {
        match s.recs.iter().rposition(|r| !r.pinned) {
            Some(i) => {
                s.recs.remove(i);
            }
            None => break,
        }
    }
    let mut total = 0usize;
    for r in s.recs.iter_mut() {
        if let Some(b) = &r.bmp {
            total += b.len();
            if total > MAX_IMAGE_TOTAL {
                r.bmp = None;
            }
        }
    }
    drop(s);
    changed();
    id
}

/// The small picture of an image item, once it has been made.
pub fn set_thumb(id: u64, img: ImageData) {
    if let Some(r) = store().recs.iter_mut().find(|r| r.id == id) {
        r.thumb = Some(img);
    }
}

/// The history, newest first; `filter` keeps only what contains those letters (any case).
pub fn rows(filter: &str) -> Vec<Row> {
    let f = filter.trim().to_lowercase();
    let s = store();
    let mut out = Vec::with_capacity(s.recs.len());
    for r in &s.recs {
        let (code, summary, hay) = match &r.content {
            Content::Text(t) => {
                let one: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
                let short: String = one.chars().take(120).collect();
                (u8::from(is_link(t)), short, if f.is_empty() { String::new() } else { t.to_lowercase() })
            }
            Content::Files(fl) => {
                let name = match fl.len() {
                    0 => String::new(),
                    1 => file_name(&fl[0]).to_string(),
                    n => format!("{} and {} more", file_name(&fl[0]), n - 1),
                };
                let hay = if f.is_empty() { String::new() } else { fl.join("\n").to_lowercase() };
                (3, name, hay)
            }
            Content::Image { w, h } => (2, format!("Image  {w} × {h}"), "image".to_string()),
        };
        if !f.is_empty() && !hay.contains(&f) {
            continue;
        }
        let (text, chars, dims) = match &r.content {
            Content::Text(t) => (t.chars().take(400).collect::<String>(), t.chars().count(), (0, 0)),
            Content::Files(fl) => (fl.iter().map(|p| file_name(p)).collect::<Vec<_>>().join("\n"), fl.len(), (0, 0)),
            Content::Image { w, h } => (String::new(), 0, (*w, *h)),
        };
        out.push(Row {
            id: r.id,
            code,
            summary,
            age_secs: now().saturating_sub(r.at),
            thumb: r.thumb.clone(),
            text,
            chars,
            dims,
            pinned: r.pinned,
            fav: r.fav,
        });
    }
    // pinned items stay in front
    out.sort_by_key(|r| !r.pinned);
    out
}

/// The words of a text item (or the names of files) for the preview box.
pub fn preview(id: u64) -> Option<String> {
    let s = store();
    let r = s.recs.iter().find(|r| r.id == id)?;
    match &r.content {
        Content::Text(t) => Some(t.chars().take(600).collect()),
        Content::Files(f) => Some(f.iter().map(|p| file_name(p)).collect::<Vec<_>>().join("\n")),
        Content::Image { .. } => None,
    }
}

pub fn remove(id: u64) {
    store().recs.retain(|r| r.id != id);
    changed();
}

/// Things that were deleted, with the places they had, so that they can be put back.
pub struct Removed(Vec<(usize, Rec)>);

/// Delete one thing (`id`), or everything that is not pinned (None). None: there was nothing to delete.
pub fn take_out(id: Option<u64>) -> Option<Removed> {
    let mut s = store();
    let (mut kept, mut out) = (Vec::with_capacity(s.recs.len()), Vec::new());
    for (i, r) in std::mem::take(&mut s.recs).into_iter().enumerate() {
        if id.map_or(!r.pinned, |id| r.id == id) {
            out.push((i, r));
        } else {
            kept.push(r);
        }
    }
    s.recs = kept;
    drop(s);
    changed();
    (!out.is_empty()).then_some(Removed(out))
}

/// Put deleted things back where they were (one that was copied again meanwhile is there already).
pub fn put_back(removed: Removed) {
    let mut s = store();
    for (i, mut r) in removed.0 {
        // (its file may have gone with it meanwhile)
        r.filed = r.filed && r.bmp.is_none();
        if !s.recs.iter().any(|o| o.content == r.content && o.sig == r.sig) {
            let at = i.min(s.recs.len());
            s.recs.insert(at, r);
        }
    }
    drop(s);
    changed();
}

pub fn toggle_pin(id: u64) {
    if let Some(r) = store().recs.iter_mut().find(|r| r.id == id) {
        r.pinned = !r.pinned;
    }
    changed();
}

pub fn toggle_fav(id: u64) {
    if let Some(r) = store().recs.iter_mut().find(|r| r.id == id) {
        r.fav = !r.fav;
    }
    changed();
}

/// Put an item back on the clipboard. False when that is not possible (a very big image).
pub fn copy_back(hwnd: HWND, id: u64) -> bool {
    enum Out {
        Text(String),
        Files(Vec<String>),
        Image(Arc<Vec<u8>>),
        Filed(u64),
    }
    let out = {
        let s = store();
        let Some(r) = s.recs.iter().find(|r| r.id == id) else { return false };
        match &r.content {
            Content::Text(t) => Out::Text(t.clone()),
            Content::Files(f) => Out::Files(f.clone()),
            Content::Image { .. } => match &r.bmp {
                Some(b) => Out::Image(b.clone()),
                // (from before the restart: out of its file)
                None if r.filed => Out::Filed(r.sig),
                None => return false,
            },
        }
    };
    match out {
        Out::Text(t) => clip::set_text(hwnd, &t),
        Out::Files(f) => set_files(hwnd, &f),
        // the clipboard wants the picture without the file header
        Out::Image(b) if b.len() > 14 => clip::set_data(hwnd, CF_DIB.0 as u32, &b[14..]),
        Out::Image(_) => false,
        Out::Filed(sig) => {
            picture_back(sig).is_some_and(|b| b.len() > 14 && clip::set_data(hwnd, CF_DIB.0 as u32, &b[14..]))
        }
    }
}

fn set_files(hwnd: HWND, files: &[String]) -> bool {
    let header = std::mem::size_of::<DROPFILES>();
    let mut list: Vec<u16> = Vec::new();
    for f in files {
        list.extend(f.encode_utf16());
        list.push(0);
    }
    list.push(0);
    let mut bytes = vec![0u8; header];
    let df = DROPFILES { pFiles: header as u32, fWide: true.into(), ..Default::default() };
    unsafe { std::ptr::copy_nonoverlapping(&df as *const _ as *const u8, bytes.as_mut_ptr(), header) };
    bytes.extend(list.iter().flat_map(|c| c.to_le_bytes()));
    clip::set_data(hwnd, CF_HDROP.0 as u32, &bytes)
}

// ---------------------------------------------------------------------------
// p617: kept over restarts
// ---------------------------------------------------------------------------

/// A text longer than this is not kept over a restart, and all of them together only this much (bytes).
const KEEP_TEXT: usize = 512 * 1024;
const KEEP_TEXTS: usize = 6 * 1024 * 1024;
/// The files of all the images together (packed as PNG): the oldest are left out first.
const KEEP_IMAGES: u64 = 80 * 1024 * 1024;
/// How long after a change it is written down (several copies in a row are written once).
const SOON: Duration = Duration::from_millis(1200);

/// It is kept (the clipboard panel's menu turns it off).
static KEEP: AtomicBool = AtomicBool::new(false);
/// A thread is waiting to write it down.
static WAITING: AtomicBool = AtomicBool::new(false);
/// Only one writes at a time.
static WRITE: Mutex<()> = Mutex::new(());

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn list_path() -> PathBuf {
    crate::util::app_dir().join("clipboard.dat")
}

/// There while the history is not to be kept.
fn off_path() -> PathBuf {
    crate::util::app_dir().join("clipboard-off")
}

fn pictures() -> PathBuf {
    crate::util::app_dir().join("clipboard")
}

fn picture_path(sig: u64) -> PathBuf {
    pictures().join(format!("{sig:016x}.dat"))
}

/// Whether the history is kept over a restart.
pub fn kept() -> bool {
    KEEP.load(Relaxed)
}

/// Keep it from now on, or not (then what was kept is deleted at once).
pub fn set_kept(on: bool) {
    KEEP.store(on, Relaxed);
    if on {
        let _ = std::fs::remove_file(off_path());
        changed();
    } else {
        let _one = WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let _ = std::fs::write(off_path(), b"The clipboard history is not kept over a restart.\n");
        let _ = std::fs::remove_file(list_path());
        let _ = std::fs::remove_dir_all(pictures());
        store().recs.iter_mut().for_each(|r| r.filed = false);
    }
}

/// Something changed: it is written down in a moment, by a thread that is there only for that.
fn changed() {
    if !KEEP.load(Relaxed) || WAITING.swap(true, Relaxed) {
        return;
    }
    let ok = std::thread::Builder::new().name("clip-keep".into()).spawn(|| {
        std::thread::sleep(SOON);
        if WAITING.swap(false, Relaxed) {
            save_now();
        }
    });
    if ok.is_err() {
        WAITING.store(false, Relaxed);
    }
}

/// The app is closing: what has not been written down yet is written now.
pub fn flush() {
    if WAITING.swap(false, Relaxed) {
        save_now();
    }
}

/// One thing as it is written down.
#[derive(serde::Serialize, serde::Deserialize, Default, Clone, PartialEq, Debug)]
#[serde(default)]
struct Kept {
    at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    files: Vec<String>,
    /// An image: its size and the number its file is called by.
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<(u32, u32, u64)>,
    pinned: bool,
    fav: bool,
}

/// What is written down of the history: not the texts that are too long, or too much together (the newest go first).
fn to_keep(recs: &[Rec]) -> Vec<Kept> {
    let mut left = KEEP_TEXTS;
    let mut out = Vec::with_capacity(recs.len());
    for r in recs {
        let mut k = Kept { at: r.at, pinned: r.pinned, fav: r.fav, ..Default::default() };
        match &r.content {
            Content::Text(t) => {
                if t.len() > KEEP_TEXT || t.len() > left {
                    continue;
                }
                left -= t.len();
                k.text = Some(t.clone());
            }
            Content::Files(f) => k.files = f.clone(),
            Content::Image { w, h } => k.image = Some((*w, *h, r.sig)),
        }
        out.push(k);
    }
    out
}

fn from_kept(k: Kept, id: u64) -> Option<Rec> {
    let (content, sig) = match (k.text, k.image) {
        (Some(t), _) => (Content::Text(t), 0),
        (None, Some((w, h, sig))) => (Content::Image { w, h }, sig),
        (None, None) if !k.files.is_empty() => (Content::Files(k.files), 0),
        _ => return None,
    };
    let filed = matches!(content, Content::Image { .. });
    Some(Rec { id, content, at: k.at, thumb: None, bmp: None, sig, pinned: k.pinned, fav: k.fav, filed })
}

/// Write the history down. (An image goes into its file once; the files of images that are gone are deleted.)
fn save_now() {
    let _one = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if !KEEP.load(Relaxed) {
        return;
    }
    let (mut list, new): (Vec<Kept>, Vec<(u64, Arc<Vec<u8>>)>) = {
        let s = store();
        let new = s.recs.iter().filter(|r| !r.filed).filter_map(|r| Some((r.sig, r.bmp.clone()?))).collect();
        (to_keep(&s.recs), new)
    };
    let mut filed: Vec<u64> = Vec::new();
    if !new.is_empty() {
        let _ = std::fs::create_dir_all(pictures());
        let com = unsafe {
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
        };
        for (sig, bmp) in new {
            let done = picture_path(sig).exists()
                || png_of(&bmp)
                    .and_then(|png| lock_up(&png))
                    .is_some_and(|b| std::fs::write(picture_path(sig), b).is_ok());
            if done {
                filed.push(sig);
            }
        }
        if com.is_ok() {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
    // (an image without its file would come back empty; too many bytes of them: the oldest are left out, never a pinned one)
    let mut room = KEEP_IMAGES;
    let mut names: HashSet<PathBuf> = HashSet::new();
    list.retain(|k| {
        let Some((_, _, sig)) = k.image else { return true };
        let p = picture_path(sig);
        let Ok(size) = std::fs::metadata(&p).map(|m| m.len()) else { return false };
        if size > room && !k.pinned {
            return false;
        }
        room = room.saturating_sub(size);
        names.insert(p);
        true
    });
    let ok = serde_json::to_vec(&list).ok().and_then(|b| lock_up(&b)).is_some_and(|b| {
        // (beside the old one, then in its place: never half a file)
        let tmp = list_path().with_extension("new");
        std::fs::write(&tmp, b).is_ok() && std::fs::rename(&tmp, list_path()).is_ok()
    });
    if !ok {
        crate::log!("clipboard: the history could not be written down");
        return;
    }
    for f in std::fs::read_dir(pictures()).into_iter().flatten().flatten() {
        if !names.contains(&f.path()) {
            let _ = std::fs::remove_file(f.path());
        }
    }
    for r in store().recs.iter_mut().filter(|r| filed.contains(&r.sig)) {
        r.filed = true;
    }
}

/// The app starts: take back what was kept (the images' small pictures follow in a moment).
pub fn load() {
    KEEP.store(!off_path().exists(), Relaxed);
    if !kept() {
        return;
    }
    let Some(list) = std::fs::read(list_path())
        .ok()
        .and_then(|b| unlock(&b))
        .and_then(|b| serde_json::from_slice::<Vec<Kept>>(&b).ok())
    else {
        return;
    };
    let mut images: Vec<(u64, u64)> = Vec::new();
    {
        let mut s = store();
        for k in list.into_iter().take(MAX_ITEMS * 2) {
            let id = s.next;
            let Some(r) = from_kept(k, id) else { continue };
            s.next += 1;
            if r.filed {
                images.push((id, r.sig));
            }
            s.recs.push(r);
        }
        crate::log!("clipboard: {} things back from before", s.recs.len());
    }
    if images.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new().name("clip-back".into()).spawn(move || {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        for (id, sig) in images {
            let png = std::fs::read(picture_path(sig)).ok().and_then(|b| unlock(&b));
            if let Some(i) = png.and_then(|b| crate::gfx::image::decode(&b, 160)) {
                set_thumb(id, i);
            }
        }
    });
}

/// The newest things (for the notch's own short list, when the app starts): what each is, its small picture and its age.
pub fn newest(n: usize) -> Vec<(Content, Option<ImageData>, u64)> {
    let s = store();
    s.recs.iter().take(n).map(|r| (r.content.clone(), r.thumb.clone(), now().saturating_sub(r.at))).collect()
}

/// An image out of its file, as a BMP file again (32 bits a pixel).
fn picture_back(sig: u64) -> Option<Vec<u8>> {
    let png = std::fs::read(picture_path(sig)).ok().and_then(|b| unlock(&b))?;
    let i = crate::gfx::image::decode(&png, 16_384)?;
    let (w, h) = (i.width as usize, i.height as usize);
    let px = &i.pixels;
    if w == 0 || h == 0 || px.len() < w * h * 4 {
        return None;
    }
    let mut b = Vec::with_capacity(54 + w * h * 4);
    b.extend(b"BM");
    b.extend(((54 + w * h * 4) as u32).to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(54u32.to_le_bytes());
    for v in [40u32, w as u32, h as u32, 1 | 32 << 16, 0, (w * h * 4) as u32, 0, 0, 0, 0] {
        b.extend(v.to_le_bytes());
    }
    // (a BMP begins with its lowest line)
    for row in px[..w * h * 4].chunks_exact(w * 4).rev() {
        b.extend(row);
    }
    Some(b)
}

/// A BMP file as a PNG, all of it in memory (nothing of it ever lies about on the disk unlocked).
fn png_of(bmp: &[u8]) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::StructuredStorage::IPropertyBag2;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, STATFLAG_NONAME, STREAM_SEEK_SET};
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let from = wic.CreateStream().ok()?;
        from.InitializeFromMemory(bmp).ok()?;
        let dec = wic.CreateDecoderFromStream(&from, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let pic = dec.GetFrame(0).ok()?;
        let to = windows::Win32::UI::Shell::SHCreateMemStream(None)?;
        let enc = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()).ok()?;
        enc.Initialize(&to, WICBitmapEncoderNoCache).ok()?;
        let (mut fr, mut opts): (Option<IWICBitmapFrameEncode>, Option<IPropertyBag2>) = (None, None);
        enc.CreateNewFrame(&mut fr, &mut opts).ok()?;
        let fr = fr?;
        fr.Initialize(opts.as_ref()).ok()?;
        // (the clipboard's pictures often have no see-through part, only an unused byte: made plainly solid)
        let mut want = GUID_WICPixelFormat32bppBGRA;
        let solid = WICConvertBitmapSource(&want, &pic).ok()?;
        let (mut w, mut h) = (0, 0);
        solid.GetSize(&mut w, &mut h).ok()?;
        fr.SetSize(w, h).ok()?;
        fr.SetPixelFormat(&mut want).ok()?;
        fr.WriteSource(&solid, std::ptr::null()).ok()?;
        fr.Commit().ok()?;
        enc.Commit().ok()?;
        let mut st = Default::default();
        to.Stat(&mut st, STATFLAG_NONAME).ok()?;
        let mut out = vec![0u8; usize::try_from(st.cbSize).ok()?];
        to.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut got = 0u32;
        to.Read(out.as_mut_ptr() as *mut _, out.len() as u32, Some(&mut got)).ok().ok()?;
        out.truncate(got as usize);
        (!out.is_empty()).then_some(out)
    }
}

/// Windows' data protection (DPAPI): what is locked can only be opened by this Windows account on this PC.
#[repr(C)]
struct Blob {
    len: u32,
    data: *mut u8,
}

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        from: *const Blob,
        what: *const u16,
        more: *const Blob,
        none: *const std::ffi::c_void,
        ask: *const std::ffi::c_void,
        flags: u32,
        to: *mut Blob,
    ) -> i32;
    fn CryptUnprotectData(
        from: *const Blob,
        what: *mut *mut u16,
        more: *const Blob,
        none: *const std::ffi::c_void,
        ask: *const std::ffi::c_void,
        flags: u32,
        to: *mut Blob,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    #[link_name = "LocalFree"]
    fn local_free(p: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
}

/// (never a box of Windows' asking something)
const NO_UI: u32 = 1;

fn lock_up(b: &[u8]) -> Option<Vec<u8>> {
    guard(b, true)
}

fn unlock(b: &[u8]) -> Option<Vec<u8>> {
    guard(b, false)
}

fn guard(b: &[u8], lock: bool) -> Option<Vec<u8>> {
    use std::ptr::{null, null_mut};
    let from = Blob { len: u32::try_from(b.len()).ok()?, data: b.as_ptr() as *mut u8 };
    let mut to = Blob { len: 0, data: null_mut() };
    unsafe {
        let ok = if lock {
            CryptProtectData(&from, null(), null(), null(), null(), NO_UI, &mut to)
        } else {
            CryptUnprotectData(&from, null_mut(), null(), null(), null(), NO_UI, &mut to)
        };
        if ok == 0 || to.data.is_null() {
            return None;
        }
        let out = std::slice::from_raw_parts(to.data, to.len as usize).to_vec();
        local_free(to.data as *mut _);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: u64, content: Content, sig: u64) -> Rec {
        Rec { id, content, at: 1000 + id, thumb: None, bmp: None, sig, pinned: id == 2, fav: id == 3, filed: false }
    }

    #[test]
    fn what_is_kept_comes_back_the_same() {
        let recs = vec![
            rec(1, Content::Text("two\nlines, \u{e9}\u{1f600}".into()), 0),
            rec(2, Content::Files(vec!["C:\\a b\\c.txt".into()]), 0),
            rec(3, Content::Image { w: 30, h: 20 }, u64::MAX - 5),
            // (too long to keep)
            rec(4, Content::Text("x".repeat(KEEP_TEXT + 1)), 0),
        ];
        let kept = to_keep(&recs);
        assert_eq!(kept.len(), 3);
        let json = serde_json::to_vec(&kept).unwrap();
        // (Windows locks it and opens it again; nothing of it can be read in between)
        let locked = lock_up(&json).expect("locked");
        assert!(!locked.windows(5).any(|w| w == b"lines"));
        let back: Vec<Kept> = serde_json::from_slice(&unlock(&locked).expect("opened")).unwrap();
        assert_eq!(back, kept);
        for (k, was) in back.into_iter().zip(&recs) {
            let r = from_kept(k, was.id).unwrap();
            assert!(r.content == was.content && r.sig == was.sig && r.at == was.at);
            assert!(r.pinned == was.pinned && r.fav == was.fav && r.bmp.is_none());
            assert_eq!(r.filed, matches!(r.content, Content::Image { .. }));
        }
        // (something broken is passed over, not fatal)
        assert!(from_kept(Kept::default(), 9).is_none() && unlock(b"nonsense").is_none());
    }

    /// A copied picture packed, locked, opened and made a clipboard picture again: every pixel the same.
    #[test]
    fn a_picture_comes_back_as_it_was() {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let (w, h) = (7u32, 5u32);
        let mut bmp = Vec::new();
        bmp.extend(b"BM");
        bmp.extend((54 + w * h * 4).to_le_bytes());
        bmp.extend(0u32.to_le_bytes());
        bmp.extend(54u32.to_le_bytes());
        for v in [40u32, w, h, 1 | 32 << 16, 0, w * h * 4, 0, 0, 0, 0] {
            bmp.extend(v.to_le_bytes());
        }
        // (the unused fourth byte is 0, as a screenshot has it)
        (0..w * h).for_each(|i| bmp.extend([(i * 7) as u8, (i * 3) as u8, 255 - i as u8, 0]));
        let Some(png) = png_of(&bmp) else { panic!("not packed") };
        let sig = 0x1234_5678_9abc_def0;
        std::fs::create_dir_all(pictures()).unwrap();
        std::fs::write(picture_path(sig), lock_up(&png).unwrap()).unwrap();
        let back = picture_back(sig).expect("out of its file");
        let _ = std::fs::remove_file(picture_path(sig));
        assert_eq!(back.len(), bmp.len());
        assert_eq!(back[..54], bmp[..54]);
        for (a, b) in back[54..].chunks_exact(4).zip(bmp[54..].chunks_exact(4)) {
            assert!(a[..3] == b[..3] && a[3] == 255);
        }
    }

    #[test]
    fn long_texts_together_are_kept_newest_first() {
        let t = |id: u64| rec(id, Content::Text(format!("{id}").repeat(KEEP_TEXT / 2)), 0);
        let recs: Vec<Rec> = (1..=9).chain(1..=9).chain(1..=9).map(t).collect();
        let kept = to_keep(&recs);
        assert!(
            kept.len() < recs.len()
                && kept.iter().filter_map(|k| Some(k.text.as_ref()?.len())).sum::<usize>() <= KEEP_TEXTS
        );
        assert_eq!(kept[0].at, recs[0].at);
    }
}
