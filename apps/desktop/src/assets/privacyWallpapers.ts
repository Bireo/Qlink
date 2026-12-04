import wp00 from "./privacy-thumbs/00_tech_grid.jpg";
import wp01 from "./privacy-thumbs/01_pixel_city.jpg";
import wp02 from "./privacy-thumbs/02_oled_black.jpg";
import wp03 from "./privacy-thumbs/03_cyber_rain.jpg";
import wp04 from "./privacy-thumbs/04_crt_green.jpg";
import wp05 from "./privacy-thumbs/05_deep_space.jpg";
import wp06 from "./privacy-thumbs/06_rainy_window.jpg";
import wp07 from "./privacy-thumbs/07_aurora_forest.jpg";
import wp08 from "./privacy-thumbs/08_retro_handheld.jpg";
import wp09 from "./privacy-thumbs/09_synthwave.jpg";
import wp10 from "./privacy-thumbs/10_ink_zen.jpg";
import wp11 from "./privacy-thumbs/11_warm_study.jpg";
import wp12 from "./privacy-thumbs/12_ceramic_day.jpg";
import { PrivacyWallpaperId } from "../types/desktop";

export interface PrivacyWallpaperPreset {
  id: PrivacyWallpaperId;
  label: string;
  thumb?: string;
}

export const PRIVACY_WALLPAPER_PRESETS: PrivacyWallpaperPreset[] = [
  { id: "tech_grid", label: "科技网格", thumb: wp00 },
  { id: "pixel_city", label: "深夜像素", thumb: wp01 },
  { id: "oled_black", label: "OLED极简", thumb: wp02 },
  { id: "cyber_rain", label: "霓虹雨夜", thumb: wp03 },
  { id: "crt_green", label: "CRT终端", thumb: wp04 },
  { id: "deep_space", label: "深空星环", thumb: wp05 },
  { id: "rainy_window", label: "雨夜窗景", thumb: wp06 },
  { id: "aurora_forest", label: "极光雪林", thumb: wp07 },
  { id: "retro_handheld", label: "复古掌机", thumb: wp08 },
  { id: "synthwave", label: "蒸汽波网", thumb: wp09 },
  { id: "ink_zen", label: "水墨禅意", thumb: wp10 },
  { id: "warm_study", label: "暖光书房", thumb: wp11 },
  { id: "ceramic_day", label: "磨砂陶瓷", thumb: wp12 },
  { id: "solid_black", label: "纯黑息屏" },
];

export function getPrivacyWallpaperLabel(id: PrivacyWallpaperId): string {
  return PRIVACY_WALLPAPER_PRESETS.find((w) => w.id === id)?.label || "科技网格";
}
