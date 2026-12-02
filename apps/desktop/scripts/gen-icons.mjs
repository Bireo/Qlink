// High-resolution 4x-supersampled Apple iOS 26 Liquid-Glass App Icon Generator for Qlink
// Outputs crisp icons to:
//   - Windows Tauri 2 (`apps/desktop/src-tauri/icons/` + `apps/desktop/public/qlink-logo.png`)
//   - iOS Asset Catalog (`mobile/ios/QlinkViewer/Assets.xcassets/AppIcon.appiconset/`)
//   - Android Mipmap Drawables (`mobile/android/app/src/main/res/mipmap-*/`)
import fs from "node:fs";
import path from "node:path";
import zlib from "node:zlib";

const repoRoot = path.resolve(import.meta.dirname, "../../..");
const tauriIcons = path.join(repoRoot, "apps/desktop/src-tauri/icons");
const webPublic = path.join(repoRoot, "apps/desktop/public");
const iosAppIcon = path.join(repoRoot, "mobile/ios/QlinkViewer/Assets.xcassets/AppIcon.appiconset");
const iosAssetsRoot = path.join(repoRoot, "mobile/ios/QlinkViewer/Assets.xcassets");
const androidRes = path.join(repoRoot, "mobile/android/app/src/main/res");

for (const dir of [tauriIcons, webPublic, iosAppIcon]) {
  fs.mkdirSync(dir, { recursive: true });
}

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c ^= buf[i];
    for (let k = 0; k < 8; k++) c = (c >>> 1) ^ (0xedb88320 & -(c & 1));
  }
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const t = Buffer.from(type, "ascii");
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([t, data])), 0);
  return Buffer.concat([len, t, data, crc]);
}

function encodePng(width, height, rgba) {
  const sig = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8;
  ihdr[9] = 6;
  const stride = width * 4;
  const raw = Buffer.alloc((stride + 1) * height);
  for (let y = 0; y < height; y++) {
    raw[y * (stride + 1)] = 0;
    rgba.copy(raw, y * (stride + 1) + 1, y * stride, (y + 1) * stride);
  }
  const idat = zlib.deflateSync(raw, { level: 9 });
  return Buffer.concat([sig, chunk("IHDR", ihdr), chunk("IDAT", idat), chunk("IEND", Buffer.alloc(0))]);
}

function clamp01(v) {
  return v < 0 ? 0 : v > 1 ? 1 : v;
}

function smoothstep(edge0, edge1, x) {
  const t = clamp01((x - edge0) / (edge1 - edge0));
  return t * t * (3 - 2 * t);
}

// Signed distance to a rounded capsule segment from (ax,ay) to (bx,by) with radius r
function sdCapsule(px, py, ax, ay, bx, by, r) {
  const pax = px - ax, pay = py - ay;
  const bax = bx - ax, bay = by - ay;
  const h = clamp01((pax * bax + pay * bay) / (bax * bax + bay * bay));
  return Math.hypot(pax - bax * h, pay - bay * h) - r;
}

/**
 * Renders the Qlink iOS-style Liquid Glass icon.
 * @param {number} size Pixel width/height
 * @param {boolean} fullBleed True for iOS AppIcon (Apple applies squircle mask automatically), false for Windows/Android transparent squircle
 */
function renderQlinkIcon(size, fullBleed = false) {
  const rgba = Buffer.alloc(size * size * 4);
  const ss = size <= 128 ? 3 : 2; // Supersampling factor
  const invSS = 1 / ss;
  const samples = ss * ss;

  for (let py = 0; py < size; py++) {
    for (let px = 0; px < size; px++) {
      let accR = 0, accG = 0, accB = 0, accA = 0;

      for (let sy = 0; sy < ss; sy++) {
        for (let sx = 0; sx < ss; sx++) {
          const u = ((px + (sx + 0.5) * invSS) / size) * 2 - 1; // -1..1
          const v = ((py + (sy + 0.5) * invSS) / size) * 2 - 1; // -1..1

          // Outer Apple continuous superellipse mask
          let maskAlpha = 1.0;
          let rimGlow = 0.0;
          if (!fullBleed) {
            const rad = 0.92;
            const n = 5.0;
            const sq = Math.pow(Math.abs(u / rad), n) + Math.pow(Math.abs(v / rad), n);
            const d = Math.pow(sq, 1 / n) - 1.0;
            maskAlpha = 1.0 - smoothstep(-0.012, 0.012, d);
            if (maskAlpha <= 0.001) continue;
            // Subtle iOS glass top-edge specular rim
            rimGlow = smoothstep(-0.055, -0.012, d) * (1.0 - smoothstep(-0.012, 0.008, d)) * clamp01(0.65 - v * 0.5);
          }

          // Rich iOS 26 sapphire-azure-cyan backdrop gradient
          const diag = clamp01((u * 0.45 + v * 0.75 + 1.0) * 0.5);
          let bgR = 44 * (1 - diag) + 10 * diag;
          let bgG = 192 * (1 - diag) + 92 * diag;
          let bgB = 255 * (1 - diag) + 242 * diag;

          // Luminous top-left skylight orb (Liquid Glass depth)
          const orb1 = Math.exp(-((u + 0.48) ** 2 + (v + 0.55) ** 2) * 2.1);
          const orb2 = Math.exp(-((u - 0.55) ** 2 + (v - 0.58) ** 2) * 2.6);
          bgR = Math.min(255, bgR + orb1 * 72 + orb2 * 20);
          bgG = Math.min(255, bgG + orb1 * 56 + orb2 * 70);
          bgB = Math.min(255, bgB + orb1 * 28 + orb2 * 45);

          // Subtle glossy glass horizon reflection curve at top
          const glassWave = smoothstep(0.08, -0.45, v + 0.14 * Math.sin(u * 2.2));
          bgR = Math.min(255, bgR + glassWave * 22);
          bgG = Math.min(255, bgG + glassWave * 24);
          bgB = Math.min(255, bgB + glassWave * 20);

          // --- Foreground Emblem: Sculpted Layered Glass "Q" + Dynamic Link Prism ---
          // Offset slightly down-right for soft ambient drop shadow
          const shU = u - 0.025, shV = v - 0.045;
          const shRingD = Math.abs(Math.hypot(shU + 0.03, shV + 0.03) - 0.37) - 0.105;
          const shTailD = sdCapsule(shU, shV, 0.12, 0.12, 0.46, 0.46, 0.095);
          const shD = Math.min(shRingD, shTailD);
          const shadow = (1.0 - smoothstep(-0.02, 0.13, shD)) * 0.28;
          bgR *= 1 - shadow;
          bgG *= 1 - shadow;
          bgB *= 1 - shadow;

          // 1) Main frosted white Q ring (centered slightly top-left to balance tail)
          const cx = -0.03, cy = -0.03;
          const distCenter = Math.hypot(u - cx, v - cy);
          const ringD = Math.abs(distCenter - 0.37) - 0.105;
          // Carve a crisp modern geometric gap where the link tail crosses
          const gapCut = sdCapsule(u, v, 0.08, 0.08, 0.36, 0.36, 0.13);
          const ringAlpha = (1.0 - smoothstep(-0.012, 0.012, ringD)) * smoothstep(-0.01, 0.02, gapCut);

          // 2) Inner translucent cyan glass core accent (echoes remote screen / signal wave)
          const innerOrb = 1.0 - smoothstep(0.11, 0.135, Math.hypot(u - cx, v - cy));

          // 3) Glowing elevated link tail prism (bottom-right)
          const tailD = sdCapsule(u, v, 0.11, 0.11, 0.45, 0.45, 0.092);
          const tailAlpha = 1.0 - smoothstep(-0.012, 0.012, tailD);

          let r = bgR, g = bgG, b = bgB;

          // Blend inner glass dot (soft luminous white-cyan)
          if (innerOrb > 0.001) {
            const a = innerOrb * 0.36;
            r = r * (1 - a) + 225 * a;
            g = g * (1 - a) + 248 * a;
            b = b * (1 - a) + 255 * a;
          }

          // Blend Q ring (pure crisp Apple white with subtle ice-blue bottom shade)
          if (ringAlpha > 0.001) {
            const shade = clamp01((v + 0.5) * 0.55);
            const rr = 255 * (1 - shade) + 230 * shade;
            const rg = 255 * (1 - shade) + 244 * shade;
            const rb = 255;
            r = r * (1 - ringAlpha) + rr * ringAlpha;
            g = g * (1 - ringAlpha) + rg * ringAlpha;
            b = b * (1 - ringAlpha) + rb * ringAlpha;
          }

          // Blend diagonal link tail (bright crystal cyan-white)
          if (tailAlpha > 0.001) {
            const tGrad = clamp01((u + v) * 0.9);
            const tr = 255 * (1 - tGrad) + 175 * tGrad;
            const tg = 255 * (1 - tGrad) + 242 * tGrad;
            const tb = 255;
            r = r * (1 - tailAlpha) + tr * tailAlpha;
            g = g * (1 - tailAlpha) + tg * tailAlpha;
            b = b * (1 - tailAlpha) + tb * tailAlpha;
          }

          // Outer specular rim highlight
          if (rimGlow > 0.001) {
            r = Math.min(255, r + rimGlow * 120);
            g = Math.min(255, g + rimGlow * 125);
            b = Math.min(255, b + rimGlow * 130);
          }

          accR += r * maskAlpha;
          accG += g * maskAlpha;
          accB += b * maskAlpha;
          accA += maskAlpha;
        }
      }

      const idx = (py * size + px) * 4;
      if (accA > 0.0001) {
        rgba[idx] = Math.round(accR / accA);
        rgba[idx + 1] = Math.round(accG / accA);
        rgba[idx + 2] = Math.round(accB / accA);
        rgba[idx + 3] = Math.round((accA / samples) * 255);
      }
    }
  }
  return encodePng(size, size, rgba);
}

function makeIco(pngBuffers, sizes) {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(pngBuffers.length, 4);
  const entries = [];
  let offset = 6 + pngBuffers.length * 16;
  for (let i = 0; i < pngBuffers.length; i++) {
    const e = Buffer.alloc(16);
    const s = sizes[i];
    e[0] = s >= 256 ? 0 : s;
    e[1] = s >= 256 ? 0 : s;
    e.writeUInt16LE(1, 4);
    e.writeUInt16LE(32, 6);
    e.writeUInt32LE(pngBuffers[i].length, 8);
    e.writeUInt32LE(offset, 12);
    offset += pngBuffers[i].length;
    entries.push(e);
  }
  return Buffer.concat([header, ...entries, ...pngBuffers]);
}

// 1. Windows Tauri 2 + Web UI icons
const p32 = renderQlinkIcon(32, false);
const p64 = renderQlinkIcon(64, false);
const p128 = renderQlinkIcon(128, false);
const p256 = renderQlinkIcon(256, false);

fs.writeFileSync(path.join(tauriIcons, "32x32.png"), p32);
fs.writeFileSync(path.join(tauriIcons, "128x128.png"), p128);
fs.writeFileSync(path.join(tauriIcons, "icon.png"), p256);
fs.writeFileSync(path.join(tauriIcons, "icon.ico"), makeIco([p32, p64, p128, p256], [32, 64, 128, 256]));
fs.writeFileSync(path.join(webPublic, "qlink-logo.png"), p256);

// 2. iOS AppIcon (1024x1024 full-bleed for iOS 16-26 automatic Apple squircle + Liquid Glass)
const p1024 = renderQlinkIcon(1024, true);
fs.writeFileSync(path.join(iosAppIcon, "AppIcon-1024.png"), p1024);
fs.writeFileSync(
  path.join(iosAssetsRoot, "Contents.json"),
  JSON.stringify({ info: { author: "xcode", version: 1 } }, null, 2)
);
fs.writeFileSync(
  path.join(iosAppIcon, "Contents.json"),
  JSON.stringify(
    {
      images: [
        {
          filename: "AppIcon-1024.png",
          idiom: "universal",
          platform: "ios",
          size: "1024x1024",
        },
      ],
      info: { author: "xcode", version: 1 },
    },
    null,
    2
  )
);

// 3. Android Launcher Icons (all standard densities)
const androidSizes = [
  ["mipmap-mdpi", 48],
  ["mipmap-hdpi", 72],
  ["mipmap-xhdpi", 96],
  ["mipmap-xxhdpi", 144],
  ["mipmap-xxxhdpi", 192],
];
for (const [folder, sz] of androidSizes) {
  const dir = path.join(androidRes, folder);
  fs.mkdirSync(dir, { recursive: true });
  const png = renderQlinkIcon(sz, false);
  fs.writeFileSync(path.join(dir, "ic_launcher.png"), png);
  fs.writeFileSync(path.join(dir, "ic_launcher_round.png"), png);
}

console.log("Generated bespoke iOS-style Liquid Glass Qlink icons for Windows, iOS, and Android!");
