//! All unsafe Win32 FFI lives here, behind safe functions.

use std::cell::RefCell;
use std::collections::hash_map::{Entry as Slot, HashMap};
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, SystemTime};
use windows::core::{w, Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{
    GlobalFree, FILETIME, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, IDataObject, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, IContextMenu, IContextMenu2, IContextMenu3, ILFindLastID, ILFree,
    IShellFolder, SHBindToParent, SHCreateShellItemArrayFromIDLists, SHGetFileInfoW,
    SHMultiFileProperties, SHObjectProperties, SHParseDisplayName,
    SetCurrentProcessExplicitAppUserModelID, CMF_NORMAL, CMINVOKECOMMANDINFO, SHFILEINFOW,
    SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES, SHOP_FILEPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreatePopupMenu, DefWindowProcW, DestroyIcon, DestroyMenu, GetCursorPos,
    GetIconInfo, SetWindowLongPtrW, TrackPopupMenu, GWLP_WNDPROC, HICON, HMENU, ICONINFO,
    SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM,
    WM_MENUCHAR, WNDPROC,
};

/// 100 ns ticks between 1601-01-01 (FILETIME epoch) and 1970-01-01.
const EPOCH_TICKS: i64 = 116_444_736_000_000_000;

fn to_ticks(t: SystemTime) -> Option<i64> {
    let unix = match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos() / 100).ok()?,
        Err(e) => -i64::try_from(e.duration().as_nanos() / 100).ok()?,
    };
    // Whole seconds: SYSTEMTIME drops sub-millisecond ticks, which would skew the diff.
    let t = unix.checked_add(EPOCH_TICKS).filter(|&t| t >= 0)?;
    Some(t - t % 10_000_000)
}

fn ft_ticks(ft: FILETIME) -> i64 {
    ((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)) as i64
}

/// Local-time offset from UTC in seconds at instant `t`, using the current
/// time zone's DST rules for that date. Returns 0 if Windows can't convert it.
pub fn local_offset(t: SystemTime) -> i64 {
    let Some(ticks) = to_ticks(t) else { return 0 };
    let utc_ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local, mut local_ft) = (
        SYSTEMTIME::default(),
        SYSTEMTIME::default(),
        FILETIME::default(),
    );
    // SAFETY: all pointers refer to live, properly typed stack values.
    let ok = unsafe {
        FileTimeToSystemTime(&utc_ft, &mut utc).is_ok()
            && SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_ok()
            && SystemTimeToFileTime(&local, &mut local_ft).is_ok()
    };
    if !ok {
        return 0;
    }
    (ft_ticks(local_ft) - ticks) / 10_000_000
}

/// Mouse position in physical screen pixels; works while another app drags over the window.
/// Explicit AppUserModelID so the taskbar button (pinned or running) shows the
/// exe's embedded icon instead of a generic one. Call once at startup, before
/// any window is created. Failure is non-fatal: the window icon still applies.
pub fn set_app_user_model_id() {
    // SAFETY: `id` is a NUL-terminated wide literal; the call copies it.
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(w!("RWManager.App")) };
}
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    // SAFETY: `p` is a live stack value.
    unsafe { GetCursorPos(&mut p) }.ok()?;
    Some((p.x, p.y))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    Local,
    Removable,
    Cd,
    Network,
    Other,
}

impl DriveKind {
    pub fn name(self) -> &'static str {
        match self {
            DriveKind::Local => "Local Disk",
            DriveKind::Removable => "Removable Disk",
            DriveKind::Cd => "CD Drive",
            DriveKind::Network => "Network Drive",
            DriveKind::Other => "Drive",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Drive {
    pub root: PathBuf,
    pub kind: DriveKind,
    /// Volume label; empty if unnamed, not ready or not read yet.
    pub label: String,
    /// (total, free) bytes; `None` if not ready or not read yet.
    pub space: Option<(u64, u64)>,
}

impl Drive {
    /// Root and type only; touches no media, so it is safe on the UI thread.
    pub fn new(root: &Path) -> Self {
        let w = wide(root);
        // SAFETY: `w` is NUL-terminated and outlives the call.
        let kind = match unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) } {
            2 => DriveKind::Removable,
            3 | 6 => DriveKind::Local, // fixed, RAM disk
            4 => DriveKind::Network,
            5 => DriveKind::Cd,
            _ => DriveKind::Other,
        };
        Self {
            root: root.to_path_buf(),
            kind,
            label: String::new(),
            space: None,
        }
    }

    /// "Windows (C:)", or "Local Disk (C:)" when unnamed.
    pub fn title(&self) -> String {
        let name = if self.label.is_empty() {
            self.kind.name()
        } else {
            &self.label
        };
        let letter = self.root.display().to_string();
        format!("{name} ({})", letter.trim_end_matches('\\'))
    }
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Root paths (`C:\`) of the drive letters in use. Instant: no device is touched.
pub fn drives() -> Vec<PathBuf> {
    // SAFETY: no arguments; returns a bitmask.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| PathBuf::from(format!("{}:\\", (b'A' + i) as char)))
        .collect()
}

/// Type, label and space. A drive that isn't ready comes back without label/space.
/// May wait on slow or offline media, so call it off the UI thread.
pub fn drive_info(root: &Path) -> Drive {
    let mut d = Drive::new(root);
    let w = wide(root);
    let mut name = [0u16; 261];
    let (mut total, mut free) = (0u64, 0u64);
    // SAFETY: `w` is NUL-terminated; `name` is a writable buffer sized by its slice; the
    // out pointers refer to live locals. The error mode only suppresses "insert a disk" dialogs.
    let (vol, space) = unsafe {
        let _ = SetThreadErrorMode(SEM_FAILCRITICALERRORS, None);
        (
            GetVolumeInformationW(PCWSTR(w.as_ptr()), Some(&mut name), None, None, None, None)
                .is_ok(),
            GetDiskFreeSpaceExW(
                PCWSTR(w.as_ptr()),
                None,
                Some(&mut total as *mut u64),
                Some(&mut free as *mut u64),
            )
            .is_ok(),
        )
    };
    if vol {
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        d.label = String::from_utf16_lossy(&name[..len]);
    }
    d.space = space.then_some((total, free));
    d
}

// --- Clipboard -------------------------------------------------------------------------------

/// Standard formats (winuser.h), kept local so no extra crate feature is needed.
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;
/// sizeof(DROPFILES): pFiles u32, pt POINT (2 x i32), fNC BOOL, fWide BOOL.
const DROPFILES_LEN: u32 = 20;

/// Serializes `paths` as a CF_HDROP block: DROPFILES header, then wide NUL-separated
/// paths ending with an extra NUL.
pub fn encode_dropfiles(paths: &[PathBuf]) -> Vec<u8> {
    let mut v = DROPFILES_LEN.to_le_bytes().to_vec();
    v.extend([0; 12]); // pt, fNC
    v.extend(1u32.to_le_bytes()); // fWide
    let units = paths
        .iter()
        .flat_map(|p| p.as_os_str().encode_wide().chain(Some(0)));
    let end = if paths.is_empty() { 2 } else { 1 };
    for u in units.chain(std::iter::repeat_n(0, end)) {
        v.extend(u.to_le_bytes());
    }
    v
}

/// Little-endian UTF-16 units; a trailing odd byte is ignored.
fn u16s(b: &[u8]) -> Vec<u16> {
    b.as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect()
}

/// Parses a CF_HDROP block. `None` if malformed, unterminated or ANSI.
/// Bytes after the terminator are ignored (GlobalSize may round up).
pub fn decode_dropfiles(data: &[u8]) -> Option<Vec<PathBuf>> {
    let u32_at = |i: usize| Some(u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?));
    let start = u32_at(0)? as usize;
    // ponytail: ANSI lists (fWide = 0) come only from pre-2000 apps; decode via the ANSI code page if ever needed.
    if start < DROPFILES_LEN as usize || u32_at(16)? == 0 {
        return None;
    }
    let units = u16s(data.get(start..)?);
    let (mut out, mut rest) = (Vec::new(), &units[..]);
    loop {
        let n = rest.iter().position(|&u| u == 0)?; // unterminated: maybe truncated, reject
        if n == 0 {
            return Some(out);
        }
        out.push(PathBuf::from(OsString::from_wide(&rest[..n])));
        rest = &rest[n + 1..];
    }
}

/// An open system clipboard; closed on drop.
struct OpenClip;

impl OpenClip {
    /// Retries briefly: another program may hold the clipboard for a moment.
    fn open() -> Result<Self, String> {
        for _ in 0..10 {
            // SAFETY: no pointers; paired with CloseClipboard in Drop.
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(OpenClip);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err("The clipboard is in use by another program".into())
    }

    fn put(&self, format: u32, bytes: &[u8]) -> Result<(), String> {
        // SAFETY: the block holds `bytes.len()` bytes and is written only while locked. On
        // success the clipboard owns it; otherwise it is freed here.
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(|e| e.message())?;
            let p = GlobalLock(h).cast::<u8>();
            if p.is_null() {
                let _ = GlobalFree(Some(h));
                return Err("Out of memory".into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            let _ = GlobalUnlock(h);
            if let Err(e) = SetClipboardData(format, Some(HANDLE(h.0))) {
                let _ = GlobalFree(Some(h));
                return Err(e.message());
            }
        }
        Ok(())
    }

    fn get(&self, format: u32) -> Option<Vec<u8>> {
        // SAFETY: the clipboard is open, so the handle stays valid until close; the block is
        // read only within its GlobalSize while locked.
        unsafe {
            let g = HGLOBAL(GetClipboardData(format).ok()?.0);
            let p = GlobalLock(g).cast::<u8>().cast_const();
            if p.is_null() {
                return None;
            }
            let v = std::slice::from_raw_parts(p, GlobalSize(g)).to_vec();
            let _ = GlobalUnlock(g);
            Some(v)
        }
    }
}

impl Drop for OpenClip {
    fn drop(&mut self) {
        // SAFETY: this value exists only while the clipboard is open.
        let _ = unsafe { CloseClipboard() };
    }
}

fn drop_effect_format() -> u32 {
    // SAFETY: static NUL-terminated string; 0 on failure, which no lookup matches.
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}

/// Puts `paths` on the system clipboard like Explorer: CF_HDROP + "Preferred DropEffect".
pub fn set_clipboard_files(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    let c = OpenClip::open()?;
    // SAFETY: the clipboard is open (held by `c`).
    unsafe { EmptyClipboard() }.map_err(|e| e.message())?;
    c.put(CF_HDROP, &encode_dropfiles(paths))?;
    let effect = if cut {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    };
    c.put(drop_effect_format(), &effect.to_le_bytes())
}

/// Files on the system clipboard and whether they were cut. `Ok(None)` if it holds no files.
pub fn clipboard_files() -> Result<Option<(Vec<PathBuf>, bool)>, String> {
    let c = OpenClip::open()?;
    let Some(data) = c.get(CF_HDROP) else {
        return Ok(None);
    };
    let paths = decode_dropfiles(&data).ok_or("Unreadable file list on the clipboard")?;
    let effect = c
        .get(drop_effect_format())
        .and_then(|b| Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?)))
        .unwrap_or(DROPEFFECT_COPY);
    // Move only when move is the sole preference; anything else copies, which loses nothing.
    let cut = effect & DROPEFFECT_MOVE != 0 && effect & DROPEFFECT_COPY == 0;
    Ok(Some((paths, cut)))
}

/// Empties the system clipboard (after a cut is pasted, like Explorer).
pub fn clear_clipboard() -> Result<(), String> {
    let _c = OpenClip::open()?;
    // SAFETY: the clipboard is open (held by `_c`).
    unsafe { EmptyClipboard() }.map_err(|e| e.message())
}

/// Clipboard text with CRLF turned into LF; `None` if it holds no text.
pub fn clipboard_text() -> Option<String> {
    let data = OpenClip::open().ok()?.get(CF_UNICODETEXT)?;
    let units = u16s(&data);
    let len = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    Some(String::from_utf16_lossy(&units[..len]).replace("\r\n", "\n"))
}

// --- Shell icons -----------------------------------------------------------------------------

/// What to ask the shell for. Ordinary files share one icon per extension.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IconSource {
    Folder,
    /// Lowercase extension without the dot; empty for none.
    Ext(String),
    /// The item's own icon: .exe, .ico, .lnk, .url and drive roots.
    Path(PathBuf),
}

impl IconSource {
    pub fn for_file(path: &Path, is_dir: bool) -> Self {
        if path.parent().is_none() {
            return IconSource::Path(path.to_path_buf()); // drive root
        }
        if is_dir {
            return IconSource::Folder;
        }
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "exe" | "ico" | "lnk" | "url" => IconSource::Path(path.to_path_buf()),
            _ => IconSource::Ext(ext),
        }
    }
}

/// (source, large). Small icons for Details/List, large for the Icons view and This PC.
pub type IconKey = (IconSource, bool);

/// Straight-alpha RGBA, `width * height * 4` bytes.
pub struct IconImage {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// GetDIBits BGRA to RGBA. Icons with no alpha at all take it from the AND mask
/// (a set mask pixel is transparent).
fn bgra_to_rgba(mut px: Vec<u8>, mask: Option<&[u8]>) -> Vec<u8> {
    let has_alpha = px.iter().skip(3).step_by(4).any(|&a| a != 0);
    for (i, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        p.swap(0, 2);
        if !has_alpha {
            let clear = mask.and_then(|m| m.get(i * 4)).is_some_and(|&b| b != 0);
            p[3] = if clear { 0 } else { 255 };
        }
    }
    px
}

/// Top-down 32-bit pixels of `bm`; `None` if GetDIBits fails.
/// SAFETY: `dc` must be a valid DC and `bm` a valid bitmap not selected into a DC.
unsafe fn dib(dc: HDC, bm: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    // SAFETY: `px` holds exactly h rows of w 32-bit pixels, as `bi` describes.
    let n = unsafe {
        GetDIBits(
            dc,
            bm,
            0,
            h as u32,
            Some(px.as_mut_ptr().cast()),
            &mut bi,
            DIB_RGB_COLORS,
        )
    };
    (n == h).then_some(px)
}

/// Copies an icon's pixels out. Monochrome icons (no color bitmap) give `None`.
fn hicon_rgba(icon: HICON) -> Option<IconImage> {
    let mut ii = ICONINFO::default();
    // SAFETY: `icon` is a live icon; GetIconInfo creates two bitmaps, both deleted below and
    // never selected into a DC. `bm` is a live out struct of the stated size.
    unsafe {
        GetIconInfo(icon, &mut ii).ok()?;
        let mut bm = BITMAP::default();
        let got = !ii.hbmColor.is_invalid()
            && GetObjectW(
                HGDIOBJ(ii.hbmColor.0),
                size_of::<BITMAP>() as i32,
                Some((&raw mut bm).cast()),
            ) != 0;
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        let mut img = None;
        if got && (1..=256).contains(&w) && (1..=256).contains(&h) {
            let dc = GetDC(None);
            if !dc.is_invalid() {
                let px = dib(dc, ii.hbmColor, w, h);
                let mask = dib(dc, ii.hbmMask, w, h);
                ReleaseDC(None, dc);
                img = px.map(|px| IconImage {
                    width: w as usize,
                    height: h as usize,
                    rgba: bgra_to_rgba(px, mask.as_deref()),
                });
            }
        }
        let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        img
    }
}

/// COM on this thread while alive; the shell needs it. Nesting is fine (ref-counted).
struct Com(bool);

impl Com {
    fn init() -> Self {
        // SAFETY: no pointers; a successful init is balanced in Drop.
        Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx in `init`.
            unsafe { CoUninitialize() };
        }
    }
}

/// The shell's small or large icon for `src`. May hit the disk (and slow drives for
/// `Path`), so call it off the UI thread; `IconCache` does.
pub fn icon_rgba(src: &IconSource, large: bool) -> Option<IconImage> {
    let (name, attrs) = match src {
        IconSource::Folder => (PathBuf::from("folder"), Some(FILE_ATTRIBUTE_DIRECTORY)),
        IconSource::Ext(e) => (
            PathBuf::from("file").with_extension(e),
            Some(FILE_ATTRIBUTE_NORMAL),
        ),
        IconSource::Path(p) => (p.clone(), None),
    };
    let size = if large {
        SHGFI_LARGEICON
    } else {
        SHGFI_SMALLICON
    };
    let flags = match attrs {
        Some(_) => SHGFI_ICON | size | SHGFI_USEFILEATTRIBUTES,
        None => SHGFI_ICON | size,
    };
    // Concurrent first calls race inside the shell (one of them gets no icon), so serialize.
    static SHELL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = SHELL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _com = Com::init();
    let w = wide(&name);
    let mut fi = SHFILEINFOW::default();
    // SAFETY: `w` is NUL-terminated; `fi` is a live out struct of the stated size. The
    // returned icon is owned here and destroyed after copying.
    unsafe {
        let ok = SHGetFileInfoW(
            PCWSTR(w.as_ptr()),
            attrs.unwrap_or(FILE_FLAGS_AND_ATTRIBUTES(0)),
            Some(&mut fi),
            size_of::<SHFILEINFOW>() as u32,
            flags,
        );
        if ok == 0 || fi.hIcon.is_invalid() {
            return None;
        }
        let img = hicon_rgba(fi.hIcon);
        let _ = DestroyIcon(fi.hIcon);
        img
    }
}

/// Session icon cache. Lookups run on one worker thread, so `get` never blocks;
/// `T` is what the caller makes of the pixels (a texture in the UI).
// ponytail: one worker, so a slow drive's icon delays the queue behind it; add workers if that shows.
pub struct IconCache<T> {
    /// `None`: loading, or failed (the caller keeps its glyph).
    slots: HashMap<IconKey, Option<T>>,
    pending: usize,
    tx: Sender<IconKey>,
    rx: Receiver<(IconKey, Option<IconImage>)>,
}

impl<T> Default for IconCache<T> {
    fn default() -> Self {
        let (tx, req) = mpsc::channel::<IconKey>();
        let (done, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _com = Com::init(); // once for the thread, not per lookup
                                    // SAFETY: only suppresses "insert a disk" dialogs on this thread.
            let _ = unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, None) };
            for key in req {
                let img = icon_rgba(&key.0, key.1);
                if done.send((key, img)).is_err() {
                    break;
                }
            }
        });
        Self {
            slots: HashMap::new(),
            pending: 0,
            tx,
            rx,
        }
    }
}

impl<T> IconCache<T> {
    /// The cached icon; the first call for a key queues a lookup and returns `None`.
    pub fn get(&mut self, key: IconKey) -> Option<&T> {
        match self.slots.entry(key) {
            Slot::Occupied(o) => o.into_mut().as_ref(),
            Slot::Vacant(v) => {
                if self.tx.send(v.key().clone()).is_ok() {
                    self.pending += 1;
                }
                v.insert(None);
                None
            }
        }
    }

    /// Stores finished lookups, converting each with `make`. True if anything arrived or
    /// is still pending, i.e. the UI should repaint.
    pub fn poll(&mut self, mut make: impl FnMut(&IconKey, IconImage) -> T) -> bool {
        let mut got = false;
        loop {
            match self.rx.try_recv() {
                Ok((key, img)) => {
                    self.pending = self.pending.saturating_sub(1);
                    let v = img.map(|i| make(&key, i));
                    self.slots.insert(key, v);
                    got = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.pending = 0;
                    break;
                }
            }
        }
        got || self.pending > 0
    }
}

// --- Shell: Properties dialog and native context menu ---------------------------------------

fn hr_msg(e: windows::core::Error) -> String {
    e.message()
}

/// An absolute shell item ID list; freed on drop.
struct Pidl(*mut ITEMIDLIST);

impl Pidl {
    fn parse(p: &Path) -> Result<Self, String> {
        let w = wide(p);
        let mut id = std::ptr::null_mut();
        // SAFETY: `w` is NUL-terminated; on success `id` is a shell allocation owned by `Pidl`.
        unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut id, 0, None) }
            .map_err(|e| format!("{}: {}", p.display(), e.message()))?;
        Ok(Pidl(id))
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: allocated by SHParseDisplayName and freed only here.
        unsafe { ILFree(Some(self.0.cast_const())) }
    }
}

fn parse_all(paths: &[PathBuf]) -> Result<Vec<Pidl>, String> {
    paths.iter().map(|p| Pidl::parse(p)).collect()
}

/// The app window: the active window of the calling (UI) thread.
fn app_hwnd() -> Result<HWND, String> {
    // SAFETY: no arguments.
    let h = unsafe { GetActiveWindow() };
    if h.is_invalid() {
        Err("The window is not active".into())
    } else {
        Ok(h)
    }
}

/// Opens the native Properties dialog for one item, or the combined one for several.
/// The dialog is modeless and runs on a shell thread, so this returns at once.
pub fn properties(paths: &[PathBuf]) -> Result<(), String> {
    let _com = Com::init();
    match paths {
        [] => Ok(()),
        [p] => {
            let w = wide(p);
            // SAFETY: `w` is NUL-terminated and outlives the call; the sheet copies the name.
            let ok = unsafe {
                SHObjectProperties(
                    app_hwnd().ok(),
                    SHOP_FILEPATH,
                    PCWSTR(w.as_ptr()),
                    PCWSTR::null(),
                )
            };
            ok.as_bool()
                .then_some(())
                .ok_or_else(|| format!("Cannot show the properties of {}", p.display()))
        }
        _ => {
            let pidls = parse_all(paths)?;
            let ids: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.0.cast_const()).collect();
            // SAFETY: every ID list in `ids` is owned by `pidls`, alive for all three calls.
            unsafe {
                let items = SHCreateShellItemArrayFromIDLists(&ids).map_err(hr_msg)?;
                let data: IDataObject = items
                    .BindToHandler(None, &BHID_DataObject)
                    .map_err(hr_msg)?;
                SHMultiFileProperties(&data, 0).map_err(hr_msg)
            }
        }
    }
}

thread_local! {
    /// While the native menu is up: the menu, which draws and fills submenus like "Send to" and
    /// "Open with" through window messages, and the window's original procedure.
    static HOOK: RefCell<(Option<IContextMenu>, isize)> = const { RefCell::new((None, 0)) };
}

/// Forwards menu messages to the shell menu; everything else goes to the original procedure.
unsafe extern "system" fn menu_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (cm, old) = HOOK.with_borrow(|h| (h.0.clone(), h.1));
    if let (Some(cm), WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) = (cm, msg) {
        // SAFETY: plain COM calls with the message as received.
        unsafe {
            if let Ok(cm3) = cm.cast::<IContextMenu3>() {
                let mut r = LRESULT(0);
                if cm3.HandleMenuMsg2(msg, wp, lp, Some(&mut r)).is_ok() {
                    return r;
                }
            } else if let Ok(cm2) = cm.cast::<IContextMenu2>() {
                if cm2.HandleMenuMsg(msg, wp, lp).is_ok() {
                    return LRESULT(0);
                }
            }
        }
    }
    // SAFETY: `old` is the procedure this window had before `MenuHook` replaced it.
    unsafe {
        match std::mem::transmute::<isize, WNDPROC>(old) {
            Some(f) => CallWindowProcW(Some(f), hwnd, msg, wp, lp),
            None => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Routes `hwnd`'s menu messages to a shell menu until dropped.
struct MenuHook(HWND);

impl MenuHook {
    /// SAFETY: `hwnd` must be a live window of the calling thread.
    unsafe fn install(hwnd: HWND, cm: &IContextMenu) -> Self {
        let proc = menu_proc as *const () as isize;
        // SAFETY: per the caller; `menu_proc` has the WNDPROC signature.
        let old = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc) };
        HOOK.with_borrow_mut(|h| *h = (Some(cm.clone()), old));
        MenuHook(hwnd)
    }
}

impl Drop for MenuHook {
    fn drop(&mut self) {
        let old = HOOK.with_borrow_mut(|h| std::mem::take(h).1);
        // SAFETY: restores the procedure saved by `install` on the same window.
        unsafe { SetWindowLongPtrW(self.0, GWLP_WNDPROC, old) };
    }
}

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: created by CreatePopupMenu and destroyed only here.
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

/// HRESULT_FROM_WIN32(ERROR_CANCELLED): the user backed out of a command's own dialog.
const E_CANCELLED: u32 = 0x8007_04C7;

/// Shows the native shell context menu for `paths` (one folder) at the mouse pointer and runs
/// the chosen command. `Ok(true)` if a command ran, `Ok(false)` if the menu was dismissed.
pub fn shell_menu(paths: &[PathBuf]) -> Result<bool, String> {
    let Some(first) = paths.first() else {
        return Ok(false);
    };
    if paths.iter().any(|p| p.parent() != first.parent()) {
        return Err("More options need items from one folder".into());
    }
    let hwnd = app_hwnd()?;
    let _com = Com::init();
    let pidls = parse_all(paths)?;
    const FIRST: u32 = 1;
    // SAFETY: every ID list is owned by `pidls` and outlives the menu; the hook is removed
    // before `cm` is released, and the menu is destroyed by its guard.
    unsafe {
        let folder: IShellFolder = SHBindToParent(pidls[0].0, None).map_err(hr_msg)?;
        let kids: Vec<*const ITEMIDLIST> = pidls
            .iter()
            .map(|p| ILFindLastID(p.0).cast_const())
            .collect();
        let cm: IContextMenu = folder.GetUIObjectOf(hwnd, &kids, None).map_err(hr_msg)?;
        let menu = Menu(CreatePopupMenu().map_err(hr_msg)?);
        cm.QueryContextMenu(menu.0, 0, FIRST, 0x7FFF, CMF_NORMAL)
            .ok()
            .map_err(hr_msg)?;
        let mut pt = POINT::default();
        GetCursorPos(&mut pt).map_err(hr_msg)?;
        let cmd = {
            let _hook = MenuHook::install(hwnd, &cm);
            let flags = TPM_RETURNCMD | TPM_RIGHTBUTTON;
            TrackPopupMenu(menu.0, flags, pt.x, pt.y, None, hwnd, None).0
        };
        let Some(offset) = (cmd as u32).checked_sub(FIRST).filter(|_| cmd > 0) else {
            return Ok(false); // dismissed
        };
        let info = CMINVOKECOMMANDINFO {
            cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
            hwnd,
            lpVerb: PCSTR(std::ptr::without_provenance(offset as usize)), // MAKEINTRESOURCEA
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        match cm.InvokeCommand(&info) {
            Err(e) if e.code().0 as u32 != E_CANCELLED => Err(e.message()),
            _ => Ok(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(t: SystemTime) {
        let off = local_offset(t);
        assert!(off.abs() <= 14 * 3600, "offset {off} out of range");
        assert_eq!(off % (15 * 60), 0, "offset {off} not a 15-minute step");
    }

    #[test]
    fn local_offset_sane() {
        let at = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        check(SystemTime::now());
        check(at(1_721_044_800)); // 2024-07-15 12:00 UTC
        check(at(1_705_320_000)); // 2024-01-15 12:00 UTC
    }

    fn system_root() -> PathBuf {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        PathBuf::from(format!("{}\\", sys.trim_end_matches('\\')))
    }

    #[test]
    fn system_drive_info() {
        let root = system_root();
        assert!(drives().contains(&root), "{:?}", drives());
        let d = drive_info(&root);
        assert_eq!(d.kind, DriveKind::Local);
        let (total, free) = d.space.expect("system drive is ready");
        assert!(total > free && free > 0, "total {total}, free {free}");
        assert!(d
            .title()
            .ends_with(&format!("({})", &root.display().to_string()[..2])));
    }

    #[test]
    fn missing_drive_has_no_size() {
        let Some(root) = (b'A'..=b'Z')
            .map(|c| PathBuf::from(format!("{}:\\", c as char)))
            .find(|p| !drives().contains(p))
        else {
            return; // every letter in use
        };
        let d = drive_info(&root);
        assert_eq!((d.space, d.label.as_str()), (None, ""));
    }

    /// Pure DROPFILES encode/decode; never touches the real clipboard.
    mod clip {
        use super::super::*;

        fn round_trip(paths: Vec<PathBuf>) {
            let data = encode_dropfiles(&paths);
            assert_eq!(&data[..4], &20u32.to_le_bytes(), "pFiles");
            assert_eq!(&data[16..20], &1u32.to_le_bytes(), "fWide");
            assert_eq!(&data[data.len() - 4..], &[0; 4], "double NUL");
            assert_eq!(decode_dropfiles(&data), Some(paths));
        }

        #[test]
        fn ascii_and_many() {
            round_trip(vec![PathBuf::from(r"C:\a.txt")]);
            round_trip(vec![
                PathBuf::from(r"C:\Users\bob\file 1.txt"),
                PathBuf::from(r"D:\dir with spaces"),
                PathBuf::from(r"\\server\share\x"),
            ]);
            round_trip(vec![]);
        }

        #[test]
        fn non_ascii() {
            round_trip(vec![
                PathBuf::from(r"C:\Пользователи\файл.txt"),
                PathBuf::from(r"C:\日本語\ファイル.doc"),
                PathBuf::from(r"C:\emoji 😀\é.txt"), // surrogate pair
            ]);
            // Unpaired surrogate: valid NTFS name, not valid UTF-16.
            let odd = OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD800, 0x78]); // C:\?x
            round_trip(vec![PathBuf::from(odd)]);
        }

        #[test]
        fn long_paths() {
            let deep = format!(r"\\?\C:\{}\end.bin", vec!["x".repeat(200); 10].join("\\"));
            assert!(deep.len() > 2000);
            round_trip(vec![PathBuf::from(&deep), PathBuf::from(r"C:\short")]);
        }

        #[test]
        fn decode_tolerates_padding_and_offset() {
            let mut data = encode_dropfiles(&[PathBuf::from(r"C:\a")]);
            data.extend([0xAB; 7]); // GlobalSize rounding garbage
            assert_eq!(decode_dropfiles(&data), Some(vec![PathBuf::from(r"C:\a")]));
            // A larger header (pFiles = 24) is honoured.
            let mut v = 24u32.to_le_bytes().to_vec();
            v.extend([0; 12]);
            v.extend(1u32.to_le_bytes());
            v.extend([0xFF; 4]);
            for u in r"C:\b".encode_utf16().chain([0, 0]) {
                v.extend(u.to_le_bytes());
            }
            assert_eq!(decode_dropfiles(&v), Some(vec![PathBuf::from(r"C:\b")]));
        }

        #[test]
        fn decode_rejects_bad_input() {
            let good = encode_dropfiles(&[PathBuf::from(r"C:\a")]);
            assert_eq!(decode_dropfiles(&[]), None);
            assert_eq!(decode_dropfiles(&good[..10]), None, "short header");
            assert_eq!(
                decode_dropfiles(&good[..good.len() - 4]),
                None,
                "unterminated"
            );
            let mut ansi = good.clone();
            ansi[16] = 0;
            assert_eq!(decode_dropfiles(&ansi), None, "ANSI");
            let mut bad_off = good;
            bad_off[0] = 0xFF;
            assert_eq!(decode_dropfiles(&bad_off), None, "offset past end");
        }
    }

    mod icons {
        use super::super::*;
        use std::time::Instant;
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXICON, SM_CXSMICON};

        fn side(large: bool) -> usize {
            // SAFETY: no pointers.
            unsafe { GetSystemMetrics(if large { SM_CXICON } else { SM_CXSMICON }) as usize }
        }

        fn check(src: IconSource) {
            for large in [false, true] {
                let img = icon_rgba(&src, large).unwrap_or_else(|| panic!("{src:?} {large}"));
                let n = side(large);
                assert_eq!((img.width, img.height), (n, n), "{src:?} {large}");
                assert_eq!(img.rgba.len(), n * n * 4, "{src:?} {large}");
                assert!(
                    img.rgba.iter().skip(3).step_by(4).any(|&a| a != 0),
                    "{src:?} blank"
                );
            }
        }

        #[test]
        fn shell_icons() {
            let txt = IconSource::for_file(Path::new(r"C:\x\Notes.TXT"), false);
            assert_eq!(txt, IconSource::Ext("txt".into()));
            check(txt);
            let dir = IconSource::for_file(Path::new(r"C:\x\sub"), true);
            assert_eq!(dir, IconSource::Folder);
            check(dir);
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
            let exe = Path::new(&root).join("explorer.exe");
            assert_eq!(
                IconSource::for_file(&exe, false),
                IconSource::Path(exe.clone())
            );
            check(IconSource::Path(exe));
            let c = Path::new(r"C:\");
            assert_eq!(IconSource::for_file(c, true), IconSource::Path(c.into()));
        }

        #[test]
        fn mask_gives_alpha() {
            let px = vec![1, 2, 3, 0, 4, 5, 6, 0];
            let mask = [0, 0, 0, 0, 255, 255, 255, 0];
            assert_eq!(bgra_to_rgba(px, Some(&mask)), [3, 2, 1, 255, 6, 5, 4, 0]);
            assert_eq!(bgra_to_rgba(vec![1, 2, 3, 9], None), [3, 2, 1, 9]);
        }

        #[test]
        fn cache_reuses_lookups() {
            let mut cache = IconCache::<usize>::default();
            let key = (IconSource::Ext("txt".into()), false);
            assert!(cache.get(key.clone()).is_none(), "first lookup is async");
            let (start, mut made) = (Instant::now(), 0);
            while cache.poll(|_, img| {
                made += 1;
                img.width
            }) {
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "lookup timed out"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(cache.get(key.clone()), Some(&side(false)));
            assert_eq!(cache.get(key), Some(&side(false)));
            assert!(!cache.poll(|_, _| unreachable!()), "cached: nothing queued");
            assert_eq!(made, 1);
        }
    }
}
