(function () {
  try {
    var raw = localStorage.getItem("qlink_prefs_v5");
    var pref = raw ? JSON.parse(raw).theme : "system";
    var dark =
      pref === "dark" ||
      (pref !== "light" &&
        window.matchMedia &&
        window.matchMedia("(prefers-color-scheme: dark)").matches);
    var theme = dark ? "dark" : "light";
    document.documentElement.setAttribute("data-theme", theme);
    document.documentElement.style.background = dark ? "#14161b" : "#f5f6f8";
  } catch (_) {}
})();
