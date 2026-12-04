//! Built-in compressed privacy screensaver wallpaper catalog & WIC JPEG decoder.
//!
//! - Full-resolution 2720x1530 JPEGs (~1.75 MB total) are compiled ONLY when the
//!   `privacy-wallpapers-full` feature is enabled (used by `qlink-host-win`).
//! - Lightweight 256x144 thumbnails (~44 KB total) are always available for Viewer UI pickers.

pub const DEFAULT_PRIVACY_WALLPAPER_ID: &str = "tech_grid";
pub const SOLID_BLACK_WALLPAPER_ID: &str = "solid_black";

#[derive(Clone, Copy, Debug)]
pub struct PrivacyWallpaperMeta {
    pub id: &'static str,
    pub label: &'static str,
    pub accent_rgb: (u8, u8, u8),
    pub is_light: bool,
    pub thumb_jpeg: &'static [u8],
}

pub static PRIVACY_WALLPAPERS: &[PrivacyWallpaperMeta] = &[
    PrivacyWallpaperMeta {
        id: "tech_grid",
        label: "科技网格",
        accent_rgb: (56, 178, 255),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/00_tech_grid.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "pixel_city",
        label: "深夜像素",
        accent_rgb: (92, 138, 230),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/01_pixel_city.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "oled_black",
        label: "OLED极简",
        accent_rgb: (64, 156, 255),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/02_oled_black.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "cyber_rain",
        label: "霓虹雨夜",
        accent_rgb: (40, 212, 232),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/03_cyber_rain.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "crt_green",
        label: "CRT终端",
        accent_rgb: (46, 224, 120),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/04_crt_green.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "deep_space",
        label: "深空星环",
        accent_rgb: (132, 148, 255),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/05_deep_space.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "rainy_window",
        label: "雨夜窗景",
        accent_rgb: (116, 168, 214),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/06_rainy_window.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "aurora_forest",
        label: "极光雪林",
        accent_rgb: (54, 218, 178),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/07_aurora_forest.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "retro_handheld",
        label: "复古掌机",
        accent_rgb: (164, 188, 114),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/08_retro_handheld.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "synthwave",
        label: "蒸汽波网",
        accent_rgb: (214, 108, 240),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/09_synthwave.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "ink_zen",
        label: "水墨禅意",
        accent_rgb: (146, 162, 178),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/10_ink_zen.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "warm_study",
        label: "暖光书房",
        accent_rgb: (238, 168, 82),
        is_light: false,
        thumb_jpeg: include_bytes!("../assets/thumbs/11_warm_study.jpg"),
    },
    PrivacyWallpaperMeta {
        id: "ceramic_day",
        label: "磨砂陶瓷",
        accent_rgb: (218, 224, 232),
        is_light: true,
        thumb_jpeg: include_bytes!("../assets/thumbs/12_ceramic_day.jpg"),
    },
    PrivacyWallpaperMeta {
        id: SOLID_BLACK_WALLPAPER_ID,
        label: "纯黑息屏",
        accent_rgb: (28, 30, 36),
        is_light: false,
        thumb_jpeg: &[],
    },
];

pub fn normalize_wallpaper_id(raw: &str) -> &'static str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_PRIVACY_WALLPAPER_ID;
    }
    let clean = trimmed.strip_prefix("wallpaper:").unwrap_or(trimmed).trim();
    for item in PRIVACY_WALLPAPERS {
        if item.id.eq_ignore_ascii_case(clean) {
            return item.id;
        }
    }
    DEFAULT_PRIVACY_WALLPAPER_ID
}

pub fn wallpaper_meta(id: &str) -> &'static PrivacyWallpaperMeta {
    let norm = normalize_wallpaper_id(id);
    PRIVACY_WALLPAPERS
        .iter()
        .find(|w| w.id == norm)
        .unwrap_or(&PRIVACY_WALLPAPERS[0])
}

pub fn wallpaper_index(id: &str) -> usize {
    let norm = normalize_wallpaper_id(id);
    PRIVACY_WALLPAPERS
        .iter()
        .position(|w| w.id == norm)
        .unwrap_or(0)
}

#[cfg(feature = "privacy-wallpapers-full")]
pub fn full_wallpaper_jpeg(id: &str) -> Option<&'static [u8]> {
    match normalize_wallpaper_id(id) {
        "tech_grid" => Some(include_bytes!("../assets/wallpapers/00_tech_grid.jpg")),
        "pixel_city" => Some(include_bytes!("../assets/wallpapers/01_pixel_city.jpg")),
        "oled_black" => Some(include_bytes!("../assets/wallpapers/02_oled_black.jpg")),
        "cyber_rain" => Some(include_bytes!("../assets/wallpapers/03_cyber_rain.jpg")),
        "crt_green" => Some(include_bytes!("../assets/wallpapers/04_crt_green.jpg")),
        "deep_space" => Some(include_bytes!("../assets/wallpapers/05_deep_space.jpg")),
        "rainy_window" => Some(include_bytes!("../assets/wallpapers/06_rainy_window.jpg")),
        "aurora_forest" => Some(include_bytes!("../assets/wallpapers/07_aurora_forest.jpg")),
        "retro_handheld" => Some(include_bytes!("../assets/wallpapers/08_retro_handheld.jpg")),
        "synthwave" => Some(include_bytes!("../assets/wallpapers/09_synthwave.jpg")),
        "ink_zen" => Some(include_bytes!("../assets/wallpapers/10_ink_zen.jpg")),
        "warm_study" => Some(include_bytes!("../assets/wallpapers/11_warm_study.jpg")),
        "ceramic_day" => Some(include_bytes!("../assets/wallpapers/12_ceramic_day.jpg")),
        SOLID_BLACK_WALLPAPER_ID => None,
        _ => Some(include_bytes!("../assets/wallpapers/00_tech_grid.jpg")),
    }
}

/// Decodes an in-memory JPEG/PNG buffer into top-down `32bpp BGRA` pixels via Windows WIC.
#[cfg(windows)]
pub fn decode_image_bgra(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
        WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };

    if bytes.is_empty() {
        return None;
    }

    unsafe {
        let hr_init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr_init == S_OK || hr_init == S_FALSE;
        if hr_init.is_err() && hr_init != RPC_E_CHANGED_MODE {
            return None;
        }

        let res = (|| -> Option<(u32, u32, Vec<u8>)> {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            let stream = factory.CreateStream().ok()?;
            stream.InitializeFromMemory(bytes).ok()?;
            let decoder = factory
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .ok()?;
            let frame = decoder.GetFrame(0).ok()?;
            let converter = factory.CreateFormatConverter().ok()?;
            converter
                .Initialize(
                    &frame,
                    &GUID_WICPixelFormat32bppBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .ok()?;
            let mut w = 0u32;
            let mut h = 0u32;
            converter.GetSize(&mut w, &mut h).ok()?;
            if w == 0 || h == 0 {
                return None;
            }
            let stride = w.checked_mul(4)?;
            let total = (stride as usize).checked_mul(h as usize)?;
            let mut bgra = vec![0u8; total];
            converter
                .CopyPixels(std::ptr::null(), stride, &mut bgra)
                .ok()?;
            Some((w, h, bgra))
        })();

        if should_uninit {
            CoUninitialize();
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_ids_and_thumbs_valid() {
        assert_eq!(PRIVACY_WALLPAPERS.len(), 14);
        assert_eq!(normalize_wallpaper_id(""), DEFAULT_PRIVACY_WALLPAPER_ID);
        assert_eq!(normalize_wallpaper_id("wallpaper:crt_green"), "crt_green");
        assert_eq!(normalize_wallpaper_id("unknown_id"), DEFAULT_PRIVACY_WALLPAPER_ID);
        for item in PRIVACY_WALLPAPERS {
            if item.id == SOLID_BLACK_WALLPAPER_ID {
                assert!(item.thumb_jpeg.is_empty());
            } else {
                // Valid JPEG SOI marker FF D8
                assert!(item.thumb_jpeg.len() > 500);
                assert_eq!(&item.thumb_jpeg[..2], &[0xFF, 0xD8]);
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn wic_decodes_embedded_thumb_and_full_wallpapers() {
        let meta = wallpaper_meta("tech_grid");
        let (tw, th, t_bgra) = decode_image_bgra(meta.thumb_jpeg).expect("decode thumb");
        assert_eq!((tw, th), (256, 144));
        assert_eq!(t_bgra.len(), 256 * 144 * 4);

        #[cfg(feature = "privacy-wallpapers-full")]
        {
            for item in PRIVACY_WALLPAPERS {
                if item.id == SOLID_BLACK_WALLPAPER_ID {
                    assert!(full_wallpaper_jpeg(item.id).is_none());
                } else {
                    let bytes = full_wallpaper_jpeg(item.id).expect("full bytes");
                    let (w, h, bgra) = decode_image_bgra(bytes).expect("decode full wallpaper");
                    assert_eq!((w, h), (2720, 1530));
                    assert_eq!(bgra.len(), 2720 * 1530 * 4);
                }
            }
        }
    }
}
