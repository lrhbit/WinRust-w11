//! WinRust menu drawing on top of native, keyboard-accessible popup menus. Desktop item menus reuse it
//! without replacing Shell command IDs or taking over extension-owned items and submenus.
#![allow(unsafe_op_in_unsafe_fn)]
use crate::ui::{fill, font, pal, sc, text, ui_face};
use std::{cell::{Cell, RefCell}, ptr};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*, UI::{Controls::*, WindowsAndMessaging::*}};

#[repr(C)]
struct Entry {
    msaa_sig: u32, // MSAAMENUINFO: signature, length, text
    msaa_len: u32,
    msaa_text: *const u16,
    label: Vec<u16>,
    glyph: &'static str,
    checked: bool,
    shell: bool,
    default: bool,
    bitmap: HBITMAP,
    checkmarks: [HBITMAP; 2], // unchecked, checked: borrowed from the Shell menu
    sep: bool,
    sub: bool,
    off: bool, // greyed out: shown, but nothing to do now
}

thread_local! {
    static ITEMS: RefCell<Vec<Box<Entry>>> = const { RefCell::new(Vec::new()) }; // alive until the menu is destroyed
    static SHELL_ROOT: Cell<HMENU> = const { Cell::new(ptr::null_mut()) };
}

unsafe fn insert(m: HMENU, id: usize, label: &str, glyph: &'static str, checked: bool, sep: bool, sub: HMENU) {
    insert_as(m, id, label, glyph, checked, sep, sub, false);
}

#[allow(clippy::too_many_arguments)]
unsafe fn insert_as(m: HMENU, id: usize, label: &str, glyph: &'static str, checked: bool, sep: bool, sub: HMENU, off: bool) {
    let label: Vec<u16> = label.encode_utf16().chain([0]).collect();
    let mut e = Box::new(Entry { msaa_sig: 0xAA0D_F00D, msaa_len: label.len() as u32 - 1, msaa_text: ptr::null(), label, glyph, checked, shell: false, default: false, bitmap: ptr::null_mut(), checkmarks: [ptr::null_mut(); 2], sep, sub: !sub.is_null(), off });
    e.msaa_text = e.label.as_ptr();
    let mut mi: MENUITEMINFOW = std::mem::zeroed();
    mi.cbSize = size_of::<MENUITEMINFOW>() as u32;
    mi.fMask = MIIM_FTYPE | MIIM_ID | MIIM_DATA | MIIM_STATE | if sub.is_null() { 0 } else { MIIM_SUBMENU };
    mi.fType = MFT_OWNERDRAW | if sep { MFT_SEPARATOR } else { 0 };
    mi.fState = if checked { MFS_CHECKED } else { 0 } | if off { MFS_DISABLED } else { 0 };
    mi.wID = id as u32;
    mi.hSubMenu = sub;
    mi.dwItemData = &*e as *const Entry as usize;
    InsertMenuItemW(m, GetMenuItemCount(m) as u32, 1, &mi);
    ITEMS.with_borrow_mut(|v| v.push(e));
}

pub unsafe fn item(m: HMENU, id: usize, glyph: &'static str, label: &str, checked: bool) {
    insert(m, id, label, glyph, checked, false, std::ptr::null_mut());
}

/// An item that is there but greyed out, as Windows shows Paste with nothing to paste (#438).
pub unsafe fn item_off(m: HMENU, id: usize, glyph: &'static str, label: &str) {
    insert_as(m, id, label, glyph, false, false, std::ptr::null_mut(), true);
}

pub unsafe fn sep(m: HMENU) {
    insert(m, 0, "", "", false, true, std::ptr::null_mut());
}

pub unsafe fn submenu(m: HMENU, glyph: &'static str, label: &str, sub: HMENU) {
    insert(m, 0, label, glyph, false, false, sub);
}

/// Shows the menu at the pointer and returns the picked id (0: none). Destroys the menu.
pub unsafe fn track(h: HWND, m: HMENU) -> i32 {
    track_at(h, m, None)
}

pub unsafe fn track_at(h: HWND, m: HMENU, at: Option<POINT>) -> i32 {
    let bg = CreateSolidBrush(pal().bg);
    let mut info: MENUINFO = std::mem::zeroed();
    info.cbSize = size_of::<MENUINFO>() as u32;
    info.fMask = MIM_BACKGROUND | MIM_APPLYTOSUBMENUS;
    info.hbrBack = bg;
    SetMenuInfo(m, &info);
    let pt = at.unwrap_or_else(|| {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt);
        pt
    });
    let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, h, std::ptr::null());
    DestroyMenu(m);
    DeleteObject(bg as _);
    ITEMS.with_borrow_mut(|v| v.clear());
    id
}

/// The HMENU stays alive while the Shell invokes its verb. Keep every item payload and brush alive with it.
pub struct Popup {
    menu: HMENU,
    brush: Option<HBRUSH>,
}

impl Popup {
    pub fn new(menu: HMENU) -> Self { Self { menu, brush: None } }

    pub unsafe fn apply_shell_theme(&mut self) {
        let bg = CreateSolidBrush(pal().bg);
        if bg.is_null() { return; }
        let info = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: bg,
            ..Default::default()
        };
        if SetMenuInfo(self.menu, &info) != 0 {
            self.brush = Some(bg);
            SHELL_ROOT.set(self.menu);
        } else {
            DeleteObject(bg);
        }
    }
}

pub fn themed_shell_active() -> bool { !SHELL_ROOT.get().is_null() }

impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            DestroyMenu(self.menu);
            if let Some(bg) = self.brush {
                DeleteObject(bg);
                ITEMS.with_borrow_mut(Vec::clear);
            }
        }
        if SHELL_ROOT.get() == self.menu { SHELL_ROOT.set(ptr::null_mut()); }
    }
}

/// Called after the Shell's WM_INITMENUPOPUP so it can finish the menu before we restyle its ordinary rows.
pub unsafe fn init_shell_popup(m: HMENU) {
    if m.is_null() || m != SHELL_ROOT.get() { return; }
    for pos in 0..GetMenuItemCount(m).max(0) as u32 {
        let mut mi = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE | MIIM_ID | MIIM_DATA | MIIM_STATE | MIIM_SUBMENU | MIIM_STRING | MIIM_BITMAP | MIIM_CHECKMARKS,
            ..Default::default()
        };
        if GetMenuItemInfoW(m, pos, 1, &mut mi) == 0 { continue; }
        // Only restyle standard rows. Owner-draw, extension data, and callback bitmaps stay with their owner.
        if mi.fType & (MFT_OWNERDRAW | MFT_BITMAP) != 0 || mi.dwItemData != 0 { continue; }
        let bitmaps = [mi.hbmpItem, mi.hbmpChecked, mi.hbmpUnchecked];
        if bitmaps.into_iter().any(|b| !b.is_null() && bitmap_info(b).is_none()) { continue; }
        let sep = mi.fType & MFT_SEPARATOR != 0;
        if !sep && mi.cch == 0 { continue; }
        let mut label = vec![0; mi.cch as usize + 1];
        if !sep && GetMenuStringW(m, pos, label.as_mut_ptr(), label.len() as i32, MF_BYPOSITION) == 0 { continue; }
        let e = Box::new(Entry { off: false,
            msaa_sig: 0xAA0D_F00D, msaa_len: label.len() as u32 - 1, msaa_text: label.as_ptr(), label,
            glyph: match mi.wID {
                crate::MENU_ZIP => "\u{E8B7}",
                crate::MENU_EXTRACT => "\u{E896}",
                crate::MENU_PIN => "\u{E718}",
                crate::MENU_RENAME => "\u{E8AC}",
                crate::MENU_CMD | crate::MENU_TERM => "\u{E756}",
                crate::MENU_CODE => "\u{E943}",
                _ => "",
            },
            checked: false, shell: true, default: mi.fState & MFS_DEFAULT != 0,
            bitmap: mi.hbmpItem,
            checkmarks: [mi.hbmpUnchecked, mi.hbmpChecked],
            sep, sub: !mi.hSubMenu.is_null(),
        });
        mi.fMask = MIIM_FTYPE | MIIM_DATA | MIIM_BITMAP;
        mi.fType |= MFT_OWNERDRAW;
        mi.dwItemData = &*e as *const Entry as usize;
        mi.hbmpItem = ptr::null_mut(); // our painter draws the original bitmap, not a second system copy
        if SetMenuItemInfoW(m, pos, 1, &mi) != 0 {
            ITEMS.with_borrow_mut(|v| v.push(e));
        }
    }
}

/// The entry behind a menu message's item data, if it is one of ours (the shell's context menu draws its own).
fn ours<'a>(ctl: u32, data: usize) -> Option<&'a Entry> {
    if ctl != ODT_MENU {
        return None;
    }
    let p = ITEMS.with_borrow(|v| v.iter().map(|e| &**e as *const Entry).find(|&p| p as usize == data))?;
    Some(unsafe { &*p }) // boxed: stays put until `track` clears the list, after the menu is gone
}

fn parts(e: &Entry) -> (&[u16], &[u16]) {
    let text = &e.label[..e.msaa_len as usize];
    if let Some(i) = text.iter().position(|&ch| e.shell && ch == b'\t' as u16) {
        (&text[..i], &text[i + 1..])
    } else {
        (text, &[])
    }
}

fn accelerator(label: &[u16]) -> Option<u16> {
    let mut chars = label.iter().copied();
    while let Some(c) = chars.next() {
        if c == b'&' as u16 {
            let key = chars.next()?;
            if key != b'&' as u16 { return Some(key); }
        }
    }
    None
}

/// Native menus otherwise leave WM_MENUCHAR to the owner for themed rows with an & accelerator.
pub unsafe fn menu_char(m: HMENU, pressed: u16) -> Option<LRESULT> {
    let key = char::from_u32(pressed as u32)?.to_lowercase().next()?;
    let mut hi = None;
    let mut hits = Vec::new();
    for pos in 0..GetMenuItemCount(m).max(0) as u32 {
        let mut mi = MENUITEMINFOW { cbSize: size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_DATA | MIIM_STATE, ..Default::default() };
        if GetMenuItemInfoW(m, pos, 1, &mut mi) == 0 { continue; }
        if mi.fState & MFS_HILITE != 0 { hi = Some(pos); }
        if mi.fState & MFS_DISABLED != 0 { continue; }
        let Some(e) = ours(ODT_MENU, mi.dwItemData) else { continue };
        if e.shell && accelerator(parts(e).0).and_then(|c| char::from_u32(c as u32)).and_then(|c| c.to_lowercase().next()) == Some(key) {
            hits.push(pos);
        }
    }
    match hits.as_slice() {
        [] => None,
        [pos] => Some((pos | MNC_EXECUTE << 16) as LRESULT),
        _ => { let p = hits.iter().find(|&&p| hi.is_none_or(|hi| p > hi)).unwrap_or(&hits[0]); Some((p | MNC_SELECT << 16) as LRESULT) }
    }
}

unsafe fn bitmap_info(bitmap: HBITMAP) -> Option<BITMAP> {
    let mut b = BITMAP::default();
    (GetObjectW(bitmap, size_of::<BITMAP>() as i32, (&mut b as *mut BITMAP).cast()) != 0).then_some(b)
}

unsafe fn bitmap_icon(dc: HDC, bitmap: HBITMAP, r: RECT) {
    let Some(b) = bitmap_info(bitmap) else { return };
    let src = CreateCompatibleDC(dc);
    let old = SelectObject(src, bitmap);
    let (w, h) = (b.bmWidth.min(sc(18)), b.bmHeight.min(sc(18)));
    let (x, y) = ((r.left + r.right - w) / 2, (r.top + r.bottom - h) / 2);
    if b.bmBitsPixel == 32 {
        AlphaBlend(dc, x, y, w, h, src, 0, 0, b.bmWidth, b.bmHeight, BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8,
        });
    } else {
        StretchBlt(dc, x, y, w, h, src, 0, 0, b.bmWidth, b.bmHeight, SRCCOPY);
    }
    SelectObject(src, old);
    DeleteDC(src);
}

unsafe fn label_width(dc: HDC, chars: &[u16]) -> i32 {
    let mut bounds = RECT::default();
    DrawTextW(dc, chars.as_ptr(), chars.len() as i32, &mut bounds, DT_CALCRECT | DT_SINGLELINE);
    bounds.right
}

const MENU_CLASS: [u16; 6] = [0x23, 0x33, 0x32, 0x37, 0x36, 0x38]; // "#32768", the popup menu window class

#[derive(Clone, Copy)]
struct Shaped {
    hwnd: usize,
    w: i32,
    h: i32,
}

thread_local! {
    static SHAPED: Cell<[Shaped; 8]> = const { Cell::new([Shaped { hwnd: 0, w: 0, h: 0 }; 8]) };
}

struct Found {
    hwnds: [HWND; 8],
    n: usize,
}

unsafe extern "system" fn visit(hwnd: HWND, lp: LPARAM) -> i32 {
    let f = &mut *(lp as *mut Found);
    if f.n == f.hwnds.len() { return 1 }
    let mut class = [0u16; 8];
    let len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
    if len == 6 && class[..6] == MENU_CLASS {
        f.hwnds[f.n] = hwnd;
        f.n += 1;
    }
    1
}

/// The dark theme frames a menu with a thin rectangle and square corners, and the theme paints it, so the only way to be
/// rid of it is to take those pixels off the window: a round rectangle two pixels in, which swallows the frame and
/// leaves the corners round. DWM also gets told the window has no border, in case the frame is its own.
/// `DRAWITEMSTRUCT::hwndItem` holds the menu's `HMENU`, not a window, which is why the popups are looked up by class:
/// every menu, submenus included, is a `#32768` window of this thread.
unsafe fn shape() {
    use windows_sys::Win32::{Graphics::Dwm::DwmSetWindowAttribute, System::Threading::GetCurrentThreadId};
    const BORDER_COLOR: u32 = 34; // DWMWA_BORDER_COLOR
    const COLOR_NONE: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
    let mut f = Found { hwnds: [ptr::null_mut(); 8], n: 0 };
    EnumThreadWindows(GetCurrentThreadId(), Some(visit), &mut f as *mut Found as LPARAM);
    for hwnd in f.hwnds[..f.n].iter().copied() {
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w < 8 || h < 8 { continue }
        if SHAPED.with(|c| c.get()).iter().any(|s| s.hwnd == hwnd as usize && s.w == w && s.h == h) { continue }
        DwmSetWindowAttribute(hwnd, BORDER_COLOR, &COLOR_NONE as *const _ as *const _, size_of::<u32>() as u32);
        let d = sc(16); // the corner diameter Windows 11 gives its own menus
        let rgn = CreateRoundRectRgn(2, 2, w - 1, h - 1, d, d);
        SetWindowRgn(hwnd, rgn, TRUE); // the window owns the region from then on, so it is not deleted
        SHAPED.with(|c| {
            let mut a = c.get();
            a.rotate_left(1);
            a[7] = Shaped { hwnd: hwnd as usize, w, h };
            c.set(a);
        });
    }
}

/// WM_MEASUREITEM / WM_DRAWITEM for our items; false: an extension or the default window proc owns it.
pub unsafe fn message(h: HWND, msg: u32, lp: LPARAM) -> bool {
    if msg == WM_MEASUREITEM {
        let mi = &mut *(lp as *mut MEASUREITEMSTRUCT);
        let Some(e) = ours(mi.CtlType, mi.itemData) else { return false };
        if e.sep {
            (mi.itemWidth, mi.itemHeight) = (0, sc(9) as u32);
            return true;
        }
        let dc = GetDC(h);
        let f = font(14, if e.default { 600 } else { 400 }, ui_face()) as HFONT;
        let old = SelectObject(dc, f);
        let (label, shortcut) = parts(e);
        let width = if e.shell {
            label_width(dc, label) + if shortcut.is_empty() { 0 } else { sc(24) + label_width(dc, shortcut) }
        } else {
            let mut extent = SIZE::default();
            GetTextExtentPoint32W(dc, label.as_ptr(), label.len() as i32, &mut extent);
            extent.cx
        };
        SelectObject(dc, old);
        DeleteObject(f);
        ReleaseDC(h, dc);
        (mi.itemWidth, mi.itemHeight) = ((width + sc(76)) as u32, sc(34) as u32);
        return true;
    }
    let di = &*(lp as *const DRAWITEMSTRUCT);
    shape(); // every popup loses its frame, extension items included
    let Some(e) = ours(di.CtlType, di.itemData) else { return false };
    let (dc, r) = (di.hDC, di.rcItem);
    fill(dc, r, pal().bg, 0);
    if e.sep {
        let y = (r.top + r.bottom) / 2;
        fill(dc, RECT { left: r.left + sc(12), top: y, right: r.right - sc(12), bottom: y + 1 }, pal().line, 0);
        return true;
    }
    if di.itemState & ODS_SELECTED != 0 && !e.off {
        fill(dc, RECT { left: r.left + sc(4), top: r.top + sc(1), right: r.right - sc(4), bottom: r.bottom - sc(1) }, pal().hover, sc(8));
    }
    let disabled = di.itemState & (ODS_GRAYED | ODS_DISABLED) != 0;
    let (label, shortcut) = parts(e);
    SetBkMode(dc, TRANSPARENT as i32);
    let (f_txt, f_glyph) = (font(14, if e.default { 600 } else { 400 }, ui_face()) as HFONT, font(15, 400, winrust_common::style::icon_face()) as HFONT);
    let old = SelectObject(dc, f_glyph);
    let ink = if e.off { winrust_common::style::mix(pal().bg, pal().dim, 0.55) } else { pal().text };
    let icon = RECT { left: r.left + sc(12), right: r.left + sc(36), ..r };
    if !e.bitmap.is_null() { bitmap_icon(dc, e.bitmap, icon); }
    else { text(dc, e.glyph, icon, if e.off { ink } else { pal().dim }, DT_CENTER); }
    let right = RECT { left: r.right - sc(32), right: r.right - sc(8), ..r };
    let checked = e.checked || di.itemState & ODS_CHECKED != 0;
    let checkmark = e.checkmarks[checked as usize];
    if !checkmark.is_null() {
        let r = if !e.bitmap.is_null() && !e.sub && shortcut.is_empty() { right } else { icon };
        bitmap_icon(dc, checkmark, r);
    } else if checked {
        text(dc, "\u{E73E}", if e.sub || !shortcut.is_empty() { icon } else { right }, pal().accent, DT_CENTER);
    }
    if e.sub { text(dc, "\u{E76C}", right, pal().dim, DT_CENTER); }

    SelectObject(dc, f_txt);
    let mut bounds = RECT { left: r.left + sc(44), right: r.right - sc(30), ..r };
    if !shortcut.is_empty() {
        let mut sr = bounds;
        SetTextColor(dc, pal().dim);
        DrawTextW(dc, shortcut.as_ptr(), shortcut.len() as i32, &mut sr, DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        bounds.right -= label_width(dc, shortcut) + sc(12);
    }
    SetTextColor(dc, if e.off { ink } else if disabled { pal().dim } else { pal().text });
    let prefix = if !e.shell { DT_NOPREFIX } else if di.itemState & ODS_NOACCEL != 0 { DT_HIDEPREFIX } else { 0 };
    DrawTextW(dc, label.as_ptr(), label.len() as i32, &mut bounds, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | prefix);
    SelectObject(dc, old);
    DeleteObject(f_txt);
    DeleteObject(f_glyph);
    if e.sub {
        ExcludeClipRect(dc, r.left, r.top, r.right, r.bottom); // keeps the system from painting its own arrow over ours
    }
    true
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_standard_rows_without_replacing_shell_data_or_submenus() {
        unsafe {
            let m = CreatePopupMenu();
            let sub = CreatePopupMenu();
            let mut popup = Popup::new(m);
            let mut label = crate::w("打开(&O)\tCtrl+O");
            let mut flags = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_STRING,
                fState: MFS_DEFAULT | MFS_CHECKED,
                wID: 12, dwTypeData: label.as_mut_ptr(), ..Default::default()
            };
            assert_ne!(InsertMenuItemW(m, 0, 1, &flags), 0);

            flags.fMask |= MIIM_DATA | MIIM_SUBMENU;
            flags.fState = 0;
            flags.wID = 15;
            flags.dwItemData = 17;
            flags.hSubMenu = sub;
            assert_ne!(InsertMenuItemW(m, 1, 1, &flags), 0);
            let child = crate::w("Dynamic extension item");
            assert_ne!(AppendMenuW(sub, MF_STRING, 21, child.as_ptr()), 0);
            let callback = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_ID | MIIM_BITMAP | MIIM_STRING,
                wID: 16, hbmpItem: HBMMENU_CALLBACK, dwTypeData: label.as_mut_ptr(),
                ..Default::default()
            };
            assert_ne!(InsertMenuItemW(m, 2, 1, &callback), 0);
            assert_ne!(AppendMenuW(m, MF_OWNERDRAW, 17, 42 as *const u16), 0);

            let mut item = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_DATA | MIIM_SUBMENU | MIIM_BITMAP,
                ..Default::default()
            };
            init_shell_popup(m); // Unstyled by default
            assert_ne!(GetMenuItemInfoW(m, 0, 1, &mut item), 0);
            assert_eq!((item.fType, item.dwItemData), (MFT_STRING, 0));
            popup.apply_shell_theme();
            init_shell_popup(m);
            assert_ne!(GetMenuItemInfoW(m, 0, 1, &mut item), 0);
            assert_eq!(item.wID, 12);
            assert_eq!(item.fType, MFT_OWNERDRAW);
            assert_eq!(item.fState, MFS_DEFAULT | MFS_CHECKED);
            let owned = ours(ODT_MENU, item.dwItemData).unwrap();
            assert_eq!(String::from_utf16_lossy(parts(owned).1), "Ctrl+O");
            assert_eq!(menu_char(m, b'o' as u16), Some((MNC_EXECUTE << 16) as isize));

            assert_ne!(GetMenuItemInfoW(m, 1, 1, &mut item), 0);
            assert_eq!((item.wID, item.fType, item.dwItemData, item.hSubMenu), (15, MFT_STRING, 17, sub));
            assert_ne!(GetMenuItemInfoW(m, 2, 1, &mut item), 0);
            assert_eq!((item.wID, item.fType, item.dwItemData, item.hbmpItem), (16, MFT_STRING, 0, HBMMENU_CALLBACK));
            assert_ne!(GetMenuItemInfoW(m, 3, 1, &mut item), 0);
            assert_eq!((item.wID, item.fType, item.dwItemData), (17, MFT_OWNERDRAW, 42));
            init_shell_popup(sub);
            assert_ne!(GetMenuItemInfoW(sub, 0, 1, &mut item), 0);
            assert_eq!((item.wID, item.fType, item.dwItemData), (21, MFT_STRING, 0));
        }
    }
}
