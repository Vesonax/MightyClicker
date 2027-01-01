//! Screenshot helper: captures a top-level window (by title substring) from the
//! screen with GDI and writes a PNG.

use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HGDIOBJ, ROP_CODE,
    SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowRect, GetWindowTextW, IsWindowVisible, WNDENUMPROC,
};

use crate::util::from_wide;

fn find_window(title_part: &str) -> Option<HWND> {
    struct Ctx {
        needle: String,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return windows::core::BOOL(1);
        }
        let mut buf = [0u16; 256];
        let n = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
        let title = from_wide(&buf[..n.min(buf.len())]);
        if title.contains(&ctx.needle) {
            ctx.found = Some(hwnd);
            return windows::core::BOOL(0);
        }
        windows::core::BOOL(1)
    }
    let mut ctx = Ctx {
        needle: title_part.to_string(),
        found: None,
    };
    let proc_: WNDENUMPROC = Some(cb);
    unsafe {
        let _ = EnumWindows(proc_, LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found
}

pub fn capture(title_part: &str, out: &Path) -> Result<(u32, u32), String> {
    let hwnd = find_window(title_part)
        .ok_or_else(|| format!("no visible window with title containing {title_part:?}"))?;
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.map_err(|e| e.to_string())?;
    let w = (rect.right - rect.left).max(1);
    let h = (rect.bottom - rect.top).max(1);
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bm = CreateCompatibleBitmap(screen, w, h);
        let old: HGDIOBJ = SelectObject(mem, HGDIOBJ(bm.0));
        BitBlt(
            mem,
            0,
            0,
            w,
            h,
            Some(screen),
            rect.left,
            rect.top,
            ROP_CODE(SRCCOPY.0),
        )
        .map_err(|e| e.to_string())?;
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h; // top-down
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = 0; // BI_RGB
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(
            mem,
            bm,
            0,
            h as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut bi,
            DIB_RGB_COLORS,
        );
        if lines != h {
            return Err(format!("GetDIBits returned {lines} of {h} lines"));
        }
        // BGRA -> RGBA
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bm.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        write_png(out, w as u32, h as u32, &buf).map_err(|e| e.to_string())?;
    }
    Ok((w as u32, h as u32))
}

fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) -> Result<(), png::EncodingError> {
    let file = std::fs::File::create(path)?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(rgba)
}
