use std::{mem::size_of, ptr};

use windows::{
    Win32::{
        Foundation::{E_FAIL, HWND, RECT},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
            DeleteObject, HBITMAP,
        },
        UI::{
            Shell::*,
            WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, HICON, ICONINFO},
        },
    },
    core::{Error, Result},
};

struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: This bitmap is owned by the wrapper and was never selected into a DC.
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

pub(super) struct Icon(pub HICON);

impl Icon {
    fn from_bgra(size: usize, bytes: &[u8]) -> Result<Self> {
        if !(16..=48).contains(&size) || bytes.len() != size * size * 4 {
            return Err(Error::new(E_FAIL, "Invalid notification icon dimensions"));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: 32-bit rows need no extra padding. The DIB allocation has exactly size²×4
        // bytes, and CreateIconIndirect copies both live bitmaps before they are deleted.
        unsafe {
            let mut bits = ptr::null_mut();
            let color = Bitmap(CreateDIBSection(
                None,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            )?);
            if bits.is_null() {
                return Err(Error::new(E_FAIL, "Notification icon DIB has no pixels"));
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), bits.cast(), bytes.len());
            let stride = size.div_ceil(16) * 2;
            let mut mask_bits = vec![0_u8; stride * size];
            for y in 0..size {
                for x in 0..size {
                    if bytes[(y * size + x) * 4 + 3] == 0 {
                        mask_bits[y * stride + x / 8] |= 0x80 >> (x % 8);
                    }
                }
            }
            let mask = Bitmap(CreateBitmap(
                size as i32,
                size as i32,
                1,
                1,
                Some(mask_bits.as_ptr().cast()),
            ));
            if mask.0.is_invalid() {
                return Err(Error::from_thread());
            }
            CreateIconIndirect(&ICONINFO {
                fIcon: true.into(),
                hbmMask: mask.0,
                hbmColor: color.0,
                ..Default::default()
            })
            .map(Self)
        }
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: CreateIconIndirect returned a private icon handle owned by this wrapper.
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}

pub(super) struct Tray {
    hwnd: HWND,
    callback: u32,
    icon: Option<Icon>,
}

impl Tray {
    pub fn new(hwnd: HWND, callback: u32) -> Self {
        Self {
            hwnd,
            callback,
            icon: None,
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..Default::default()
        }
    }

    pub fn update(&mut self, add: bool, size: usize, pixels: &[u8], tooltip: &str) -> Result<()> {
        let icon = Icon::from_bgra(size, pixels)?;
        let mut data = self.data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = self.callback;
        data.hIcon = icon.0;
        for (dest, unit) in data.szTip[..127].iter_mut().zip(tooltip.encode_utf16()) {
            *dest = unit;
        }
        // SAFETY: The notification data and icon are alive for each call; Shell copies the icon.
        unsafe {
            let operation = if add { NIM_ADD } else { NIM_MODIFY };
            if !Shell_NotifyIconW(operation, &data).as_bool() {
                return Err(Error::new(
                    E_FAIL,
                    "Unable to register the notification icon",
                ));
            }
            if add {
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                if !Shell_NotifyIconW(NIM_SETVERSION, &data).as_bool() {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                    return Err(Error::new(
                        E_FAIL,
                        "Unable to enable notification icon version 4",
                    ));
                }
            }
        }
        self.icon = Some(icon);
        Ok(())
    }

    pub fn anchor(&self) -> Option<RECT> {
        let identifier = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..Default::default()
        };
        // SAFETY: The identifier points to a valid structure for this synchronous lookup.
        unsafe { Shell_NotifyIconGetRect(&identifier).ok() }
    }

    pub fn notify(&self, title: &str, text: &str) {
        let mut data = self.data();
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_WARNING | NIIF_RESPECT_QUIET_TIME;
        for (dest, unit) in data.szInfoTitle[..63].iter_mut().zip(title.encode_utf16()) {
            *dest = unit;
        }
        for (dest, unit) in data.szInfo[..255].iter_mut().zip(text.encode_utf16()) {
            *dest = unit;
        }
        // SAFETY: The synchronous call copies notification data for our registered icon.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: The window remains alive during tray cleanup and identifies our icon only.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data());
        }
    }
}
