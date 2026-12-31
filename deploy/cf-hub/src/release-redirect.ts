// Compatibility URLs redirect. The edge never fetches, caches, or streams releases.
export function legacyReleaseRedirect(method: string, url: URL): Response | null {
  if (method !== "GET" && method !== "HEAD") return null;
  const releases = "https://github.com/Bireo/Qlink/releases";
  const legacy = url.pathname.match(/^\/api\/(?:qlink\/)?update\/(latest|dev|altstore-source\.json)$/);
  if (legacy) {
    const file = legacy[1] === "altstore-source.json" ? "altstore-source.json" : "update-manifest.json";
    return Response.redirect(`${releases}/latest/download/${file}`, 302);
  }
  const dl = url.pathname.match(
    /^\/api\/qlink\/dl\/(v[0-9A-Za-z._-]+)\/(Qlink[0-9A-Za-z._-]+\.(?:exe|dmg|apk|ipa|json))$/
  );
  if (dl) return Response.redirect(`${releases}/download/${dl[1]}/${dl[2]}`, 302);
  return null;
}
