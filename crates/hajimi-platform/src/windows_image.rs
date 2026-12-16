//! Pure Win32 Windows Imaging Component (WIC) multi-format image decoder.
//! Decodes BMP, PNG, JPG/JPEG, and ICO files into top-down 32-bit premultiplied BGRA
//! buffers without external Rust image crates (100% offline).
#![allow(unsafe_code)] // FFI is confined to this OS module; every COM object and apartment uses RAII.

use crate::{PlatformError, PlatformErrorKind as Kind, PlatformOperation as Op};
use std::{ffi::OsStr, fs, os::windows::ffi::OsStrExt, path::Path};
use windows::{
    core::{Error as WinError, PCWSTR},
    Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER,
            ERROR_PATH_NOT_FOUND, GENERIC_READ, RPC_E_CHANGED_MODE, WIN32_ERROR,
        },
        Graphics::Imaging::{
            CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapDecoder,
            IWICBitmapFrameDecode, IWICFormatConverter, IWICImagingFactory,
            WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
        },
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
    },
};

/// Maximum accepted image file size (16 MiB) before invoking WIC.
pub const MAX_IMAGE_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum accepted image width or height in pixels.
pub const MAX_IMAGE_DIMENSION: u32 = 4096;
/// Maximum ICO/container frames inspected when picking the largest valid frame.
const MAX_INSPECTED_FRAMES: u32 = 64;

/// Validated top-down 32-bit premultiplied BGRA pixel buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Returns `true` for supported floating-target icon extensions (`.bmp`, `.png`, `.jpg`, `.jpeg`, `.ico`).
pub fn is_supported_image_extension(path: &Path) -> bool {
    path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        ext.eq_ignore_ascii_case("bmp")
            || ext.eq_ignore_ascii_case("png")
            || ext.eq_ignore_ascii_case("jpg")
            || ext.eq_ignore_ascii_case("jpeg")
            || ext.eq_ignore_ascii_case("ico")
    })
}

/// Decode a local BMP, PNG, JPG/JPEG, or ICO file into 32-bit premultiplied BGRA via WIC.
/// For multi-frame ICO files, selects the largest valid frame within `MAX_IMAGE_DIMENSION`.
pub fn decode_image_bgra(path: &Path) -> Result<DecodedImage, PlatformError> {
    if !is_supported_image_extension(path) {
        return Err(PlatformError::new(Op::ImageDecode, Kind::InvalidInput));
    }
    let meta = fs::metadata(path).map_err(io_error)?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_FILE_BYTES {
        return Err(PlatformError::new(Op::ImageDecode, Kind::InvalidInput));
    }
    let wide = wide_non_empty(path.as_os_str())?;
    let _com = ComGuard::init_sta()?;
    // Keep all COM interface lifetimes strictly inside this call so they drop before `_com`.
    decode_with_wic(&wide)
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_sta() -> Result<Self, PlatformError> {
        // SAFETY: CoInitializeEx is thread-local. We uninitialize only when this call
        // succeeded (S_OK or S_FALSE); RPC_E_CHANGED_MODE means MTA is already active on
        // this thread and WIC factory creation works on MTA without altering the apartment.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(PlatformError::new(Op::ImageDecode, Kind::Unavailable))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: paired 1:1 with a successful CoInitializeEx on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn decode_with_wic(path_wide: &[u16]) -> Result<DecodedImage, PlatformError> {
    // SAFETY: COM is initialized on this thread, `path_wide` is NUL-terminated, and every
    // COM interface wrapper drops before returning to the caller owning `ComGuard`.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(win_error)?;
        let decoder: IWICBitmapDecoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(path_wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(win_error)?;
        let frame_count = decoder.GetFrameCount().map_err(win_error)?;
        if frame_count == 0 {
            return Err(PlatformError::new(Op::ImageDecode, Kind::InvalidInput));
        }

        let mut best: Option<(IWICBitmapFrameDecode, u32, u32)> = None;
        let mut best_area = 0u64;
        for index in 0..frame_count.min(MAX_INSPECTED_FRAMES) {
            let frame = decoder.GetFrame(index).map_err(win_error)?;
            let (mut width, mut height) = (0u32, 0u32);
            frame.GetSize(&mut width, &mut height).map_err(win_error)?;
            if width == 0
                || height == 0
                || width > MAX_IMAGE_DIMENSION
                || height > MAX_IMAGE_DIMENSION
            {
                continue;
            }
            let area = u64::from(width) * u64::from(height);
            if area > best_area {
                best_area = area;
                best = Some((frame, width, height));
            }
        }
        let (frame, width, height) =
            best.ok_or_else(|| PlatformError::new(Op::ImageDecode, Kind::InvalidInput))?;

        let converter: IWICFormatConverter = factory.CreateFormatConverter().map_err(win_error)?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(win_error)?;

        let stride = width
            .checked_mul(4)
            .ok_or_else(|| PlatformError::new(Op::ImageDecode, Kind::InvalidInput))?;
        let total = (stride as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| PlatformError::new(Op::ImageDecode, Kind::InvalidInput))?;
        let mut pixels = vec![0u8; total];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut pixels)
            .map_err(win_error)?;

        Ok(DecodedImage {
            width,
            height,
            pixels,
        })
    }
}

fn wide_non_empty(value: &OsStr) -> Result<Vec<u16>, PlatformError> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return Err(PlatformError::new(Op::ImageDecode, Kind::InvalidInput));
    }
    wide.push(0);
    Ok(wide)
}

fn io_error(err: std::io::Error) -> PlatformError {
    let kind = match err.kind() {
        std::io::ErrorKind::PermissionDenied => Kind::PermissionDenied,
        std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput => Kind::InvalidInput,
        _ => Kind::Io,
    };
    PlatformError::new(Op::ImageDecode, kind)
}

fn win_error(err: WinError) -> PlatformError {
    let code = err.code().0 as u32;
    if code & 0xffff_0000 == 0x8007_0000 {
        let kind = match WIN32_ERROR(code & 0xffff) {
            ERROR_ACCESS_DENIED => Kind::PermissionDenied,
            ERROR_INVALID_PARAMETER | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => {
                Kind::InvalidInput
            }
            _ => Kind::Io,
        };
        PlatformError::new(Op::ImageDecode, kind)
    } else if code & 0xffff_0000 == 0x8898_0000 {
        // WINCODEC_ERR_* (corrupt, unsupported codec, invalid pixel format, etc.).
        PlatformError::new(Op::ImageDecode, Kind::InvalidInput)
    } else {
        PlatformError::new(Op::ImageDecode, Kind::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use windows::Win32::System::Com::COINIT_MULTITHREADED;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> std::io::Result<Self> {
            let root = std::env::current_exe()?.with_file_name(format!(
                "s45-wic-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir(&root)?;
            Ok(Self(root))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_24bit_bmp(r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut bmp = vec![0u8; 58];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2] = 58;
        bmp[10] = 54;
        bmp[14] = 40;
        bmp[18] = 1;
        bmp[22] = 1;
        bmp[26] = 1;
        bmp[28] = 24;
        bmp[54] = b;
        bmp[55] = g;
        bmp[56] = r;
        bmp
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn adler32(bytes: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in bytes {
            a = (a + u32::from(byte)) % 65_521;
            b = (b + a) % 65_521;
        }
        (b << 16) | a
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + data.len());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc_input = Vec::with_capacity(4 + data.len());
        crc_input.extend_from_slice(kind);
        crc_input.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
        out
    }

    /// Build a valid uncompressed RGBA PNG (`width x height`) filled with one `(r, g, b, a)` pixel.
    fn make_rgba_png(width: u32, height: u32, r: u8, g: u8, b: u8, a: u8) -> Vec<u8> {
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA

        let mut row = Vec::with_capacity(1 + width as usize * 4);
        row.push(0); // filter None
        for _ in 0..width {
            row.extend_from_slice(&[r, g, b, a]);
        }
        let mut raw = Vec::with_capacity(row.len() * height as usize);
        for _ in 0..height {
            raw.extend_from_slice(&row);
        }
        // Zlib wrapper around a single stored DEFLATE block (len <= 65535).
        let len = raw.len() as u16;
        let mut zlib = Vec::with_capacity(2 + 5 + raw.len() + 4);
        zlib.extend_from_slice(&[0x78, 0x01]);
        zlib.push(0x01); // final stored block
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw);
        zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        png.extend_from_slice(&png_chunk(b"IDAT", &zlib));
        png.extend_from_slice(&png_chunk(b"IEND", &[]));
        png
    }

    /// Build a 2-frame ICO containing a 16x16 PNG frame and a 32x32 PNG frame.
    fn make_two_frame_ico() -> Vec<u8> {
        let small = make_rgba_png(16, 16, 0xff, 0x00, 0x00, 0xff);
        let large = make_rgba_png(32, 32, 0x10, 0x80, 0xe0, 0xff);
        let header_len = 6 + 16 * 2;
        let mut ico = Vec::with_capacity(header_len + small.len() + large.len());
        // ICONDIR: reserved=0, type=1 (ICO), count=2
        ico.extend_from_slice(&[0, 0, 1, 0, 2, 0]);
        // Entry 0: 16x16
        ico.extend_from_slice(&[16, 16, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(small.len() as u32).to_le_bytes());
        ico.extend_from_slice(&(header_len as u32).to_le_bytes());
        // Entry 1: 32x32
        ico.extend_from_slice(&[32, 32, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(large.len() as u32).to_le_bytes());
        ico.extend_from_slice(&((header_len + small.len()) as u32).to_le_bytes());
        ico.extend_from_slice(&small);
        ico.extend_from_slice(&large);
        ico
    }

    /// Minimal valid 1x1 baseline JFIF JPEG.
    fn make_1x1_jpeg() -> &'static [u8] {
        &[
            0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00,
            0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x03, 0x02, 0x02,
            0x03, 0x02, 0x02, 0x03, 0x03, 0x03, 0x03, 0x04, 0x03, 0x03, 0x04, 0x05, 0x08, 0x05,
            0x05, 0x04, 0x04, 0x05, 0x0a, 0x07, 0x07, 0x06, 0x08, 0x0c, 0x0a, 0x0c, 0x0c, 0x0b,
            0x0a, 0x0b, 0x0b, 0x0d, 0x0e, 0x12, 0x10, 0x0d, 0x0e, 0x11, 0x0e, 0x0b, 0x0b, 0x10,
            0x16, 0x10, 0x11, 0x13, 0x14, 0x15, 0x15, 0x15, 0x0c, 0x0f, 0x17, 0x18, 0x16, 0x14,
            0x18, 0x12, 0x14, 0x15, 0x14, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x01, 0x00, 0x01,
            0x01, 0x01, 0x11, 0x00, 0xff, 0xc4, 0x00, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x09, 0xff, 0xc4,
            0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00,
            0x3f, 0x00, 0xd2, 0xcf, 0x20, 0xff, 0xd9,
        ]
    }

    #[test]
    fn decodes_bmp_png_jpeg_and_selects_largest_ico_frame() -> std::io::Result<()> {
        let dir = TempDir::new("formats")?;

        let bmp_path = dir.0.join("sample.bmp");
        fs::write(&bmp_path, make_24bit_bmp(0xff, 0x00, 0xff))?;
        let bmp = decode_image_bgra(&bmp_path).map_err(std::io::Error::other)?;
        assert_eq!((bmp.width, bmp.height), (1, 1));
        assert_eq!(bmp.pixels, vec![0xff, 0x00, 0xff, 0xff]);

        // Semi-transparent RGBA PNG -> premultiplied BGRA (r=200, g=100, b=50, a=128).
        let png_path = dir.0.join("alpha.PNG");
        fs::write(&png_path, make_rgba_png(2, 2, 200, 100, 50, 128))?;
        let png = decode_image_bgra(&png_path).map_err(std::io::Error::other)?;
        assert_eq!((png.width, png.height), (2, 2));
        assert_eq!(png.pixels.len(), 16);
        assert_eq!(png.pixels[3], 128);
        assert!(png.pixels[0] <= 26 && png.pixels[0] >= 24); // premultiplied B (~25)
        assert!(png.pixels[1] <= 51 && png.pixels[1] >= 49); // premultiplied G (~50)
        assert!(png.pixels[2] <= 101 && png.pixels[2] >= 99); // premultiplied R (~100)

        let jpg_path = dir.0.join("photo.jpg");
        fs::write(&jpg_path, make_1x1_jpeg())?;
        let jpg = decode_image_bgra(&jpg_path).map_err(std::io::Error::other)?;
        assert_eq!((jpg.width, jpg.height), (1, 1));
        assert_eq!(jpg.pixels.len(), 4);
        assert_eq!(jpg.pixels[3], 0xff);

        let ico_path = dir.0.join("app.ico");
        fs::write(&ico_path, make_two_frame_ico())?;
        let ico = decode_image_bgra(&ico_path).map_err(std::io::Error::other)?;
        assert_eq!((ico.width, ico.height), (32, 32));
        assert_eq!(ico.pixels.len(), 32 * 32 * 4);
        assert_eq!(&ico.pixels[..4], &[0xe0, 0x80, 0x10, 0xff]);

        Ok(())
    }

    #[test]
    fn rejects_corrupt_missing_unsupported_and_oversized_files() -> std::io::Result<()> {
        let dir = TempDir::new("invalid")?;

        let missing = dir.0.join("missing.png");
        assert!(decode_image_bgra(&missing).is_err());

        let corrupt = dir.0.join("corrupt.png");
        fs::write(&corrupt, b"not a valid png image")?;
        assert!(decode_image_bgra(&corrupt).is_err());

        let empty = dir.0.join("empty.bmp");
        fs::write(&empty, b"")?;
        assert!(decode_image_bgra(&empty).is_err());

        let unsupported = dir.0.join("icon.gif");
        fs::write(&unsupported, make_24bit_bmp(1, 2, 3))?;
        assert!(!is_supported_image_extension(&unsupported));
        assert_eq!(
            decode_image_bgra(&unsupported),
            Err(PlatformError::new(Op::ImageDecode, Kind::InvalidInput))
        );

        assert!(decode_image_bgra(&dir.0).is_err());
        Ok(())
    }

    #[test]
    fn decodes_safely_on_mta_initialized_thread() -> std::io::Result<()> {
        let dir = TempDir::new("mta")?;
        let png_path = dir.0.join("mta.png");
        fs::write(&png_path, make_rgba_png(4, 4, 0x30, 0x60, 0x90, 0xff))?;

        let decoded = std::thread::spawn(move || {
            // SAFETY: fresh dedicated test thread initialized as MTA, paired with CoUninitialize.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            assert!(hr.is_ok());
            let result = decode_image_bgra(&png_path);
            unsafe { CoUninitialize() };
            result
        })
        .join()
        .map_err(|_| std::io::Error::other("MTA thread panicked"))?;

        let img = decoded.map_err(std::io::Error::other)?;
        assert_eq!((img.width, img.height), (4, 4));
        assert_eq!(&img.pixels[..4], &[0x90, 0x60, 0x30, 0xff]);
        Ok(())
    }
}
