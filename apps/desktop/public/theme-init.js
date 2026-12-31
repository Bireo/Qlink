(function () {
  try {
    var search = window.location.search || "";
    var isUpdater = search.indexOf("mode=updater") !== -1;
    var pref = "system";
    try {
      var raw = localStorage.getItem("qlink_prefs_v5");
      if (raw) pref = JSON.parse(raw).theme;
    } catch (_) {
      // Unavailable or unreadable preferences must not suppress window setup.
    }
    var dark =
      search.indexOf("theme=dark") !== -1 ||
      (search.indexOf("theme=light") === -1 &&
        (pref === "dark" ||
          (pref !== "light" &&
            window.matchMedia &&
            window.matchMedia("(prefers-color-scheme: dark)").matches)));
    var theme = dark ? "dark" : "light";
    document.documentElement.setAttribute("data-theme", theme);
    if (isUpdater) {
      document.documentElement.setAttribute("data-window", "updater");
      document.documentElement.style.background = "transparent";
    } else {
      document.documentElement.style.background = dark ? "#14161b" : "#f5f6f8";
    }
  } catch (_) {}
})();
