(function () {
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;

  const shell = document.getElementById("app");
  const btnClose = document.getElementById("btn-close");
  const versionBadge = document.getElementById("version-badge");

  const viewInstall = document.getElementById("view-install");
  const installSubtitle = document.getElementById("install-subtitle");
  const btnInstallNow = document.getElementById("btn-install-now");
  const btnToggleCustom = document.getElementById("btn-toggle-custom");
  const customDrawer = document.getElementById("custom-drawer");
  const inputInstallDir = document.getElementById("input-install-dir");
  const btnBrowse = document.getElementById("btn-browse");
  const diskMeta = document.getElementById("disk-meta");
  const pathHint = document.getElementById("path-hint");
  const chkDesktop = document.getElementById("chk-desktop");
  const chkLaunch = document.getElementById("chk-launch");
  const chkAutostart = document.getElementById("chk-autostart");

  const viewProgress = document.getElementById("view-progress");
  const progressFill = document.getElementById("progress-fill");
  const progressTrack = document.querySelector(".progress-track");
  const progressStatus = document.getElementById("progress-status");
  const progressError = document.getElementById("progress-error");
  const progressActions = document.getElementById("progress-actions");
  const btnProgressPrimary = document.getElementById("btn-progress-primary");
  const btnProgressSecondary = document.getElementById("btn-progress-secondary");

  const viewUninstall = document.getElementById("view-uninstall");
  const chkKeepData = document.getElementById("chk-keep-data");
  const btnUninstallNow = document.getElementById("btn-uninstall-now");
  const btnUninstallCancel = document.getElementById("btn-uninstall-cancel");

  let initData = null;
  let customOpen = false;
  let pathValid = true;
  let busy = false;
  let probeTimer = null;

  function formatBytes(bytes) {
    if (!bytes || bytes <= 0) return "";
    const gb = bytes / (1024 * 1024 * 1024);
    if (gb >= 1) return `${gb.toFixed(1)} GB`;
    const mb = bytes / (1024 * 1024);
    return `${Math.max(1, Math.round(mb))} MB`;
  }

  function showOnly(panel) {
    viewInstall.classList.add("hidden");
    viewProgress.classList.add("hidden");
    viewUninstall.classList.add("hidden");
    panel.classList.remove("hidden");
  }

  function setProgress(pct, statusText, isError) {
    const safePct = Math.max(4, Math.min(100, Math.round(pct)));
    progressFill.style.width = `${safePct}%`;
    progressFill.classList.toggle("is-error", Boolean(isError));
    if (progressTrack) {
      progressTrack.setAttribute("aria-valuenow", String(safePct));
    }
    if (statusText) {
      progressStatus.textContent = statusText;
    }
  }

  function updateDirProbeUI(probe) {
    pathValid = Boolean(probe.valid);
    btnInstallNow.disabled = !pathValid;
    const reqText = initData ? `约需 ${formatBytes(initData.required_bytes)}` : "";
    if (probe.free_bytes != null) {
      diskMeta.textContent = `可用 ${formatBytes(probe.free_bytes)} · ${reqText}`;
    } else {
      diskMeta.textContent = reqText;
    }

    if (!probe.valid && probe.error) {
      pathHint.textContent = probe.error;
      pathHint.classList.add("is-error");
      pathHint.classList.remove("hidden");
    } else if (probe.requires_elevation) {
      pathHint.textContent = "该目录受系统保护，点击安装时将请求管理员权限 (UAC)";
      pathHint.classList.remove("is-error");
      pathHint.classList.remove("hidden");
    } else {
      pathHint.textContent = "";
      pathHint.classList.add("hidden");
    }
  }

  async function setCustomDrawerOpen(open) {
    customOpen = open;
    btnToggleCustom.classList.toggle("is-open", open);
    customDrawer.classList.toggle("hidden", !open);
    await invoke("resize_setup_window", { height: open ? 420 : 280 }).catch(() => {});
  }

  async function beginInstall() {
    if (busy || !pathValid) return;
    busy = true;
    btnClose.classList.add("hidden");
    progressError.classList.add("hidden");
    progressActions.classList.add("hidden");

    if (customOpen) {
      await setCustomDrawerOpen(false);
    }
    showOnly(viewProgress);
    const startPct = initData?.initial_progress || 10;
    setProgress(
      startPct,
      initData?.mode === "update"
        ? `正在更新 Qlink v${initData.version}...`
        : `正在安装 Qlink v${initData?.version || ""}...`,
      false
    );

    try {
      const res = await invoke("start_install", {
        req: {
          install_dir: inputInstallDir.value.trim() || initData.default_install_dir,
          desktop_shortcut: Boolean(chkDesktop.checked),
          autostart: Boolean(chkAutostart.checked),
          launch_after: Boolean(chkLaunch.checked),
        },
      });
      if (res === "elevating") {
        setProgress(startPct, "正在等待管理员权限授权...", false);
      }
    } catch (err) {
      busy = false;
      btnClose.classList.remove("hidden");
      if (initData?.mode === "install") {
        showOnly(viewInstall);
        pathHint.textContent = String(err);
        pathHint.classList.add("is-error");
        pathHint.classList.remove("hidden");
        if (!customOpen) await setCustomDrawerOpen(true);
      } else {
        setProgress(startPct, "更新未能继续", true);
        progressError.textContent = String(err);
        progressError.classList.remove("hidden");
        btnProgressPrimary.textContent = "重试更新";
        btnProgressSecondary.textContent = "关闭";
        btnProgressPrimary.onclick = () => void beginInstall();
        btnProgressSecondary.onclick = () => void invoke("close_setup");
        progressActions.classList.remove("hidden");
      }
    }
  }

  async function beginUninstall() {
    if (busy) return;
    busy = true;
    btnClose.classList.add("hidden");
    progressError.classList.add("hidden");
    progressActions.classList.add("hidden");
    showOnly(viewProgress);
    setProgress(12, "正在准备卸载 Qlink...", false);

    try {
      const res = await invoke("start_uninstall", {
        req: { keep_data: Boolean(chkKeepData.checked) },
      });
      if (res === "elevating") {
        setProgress(12, "正在等待管理员权限授权...", false);
      }
    } catch (err) {
      busy = false;
      btnClose.classList.remove("hidden");
      setProgress(12, "卸载未能继续", true);
      progressError.textContent = String(err);
      progressError.classList.remove("hidden");
      btnProgressPrimary.textContent = "重试卸载";
      btnProgressSecondary.textContent = "关闭";
      btnProgressPrimary.onclick = () => void beginUninstall();
      btnProgressSecondary.onclick = () => void invoke("close_setup");
      progressActions.classList.remove("hidden");
    }
  }

  btnClose.addEventListener("click", () => {
    if (!busy) void invoke("close_setup");
  });

  btnToggleCustom.addEventListener("click", () => {
    void setCustomDrawerOpen(!customOpen);
  });

  btnInstallNow.addEventListener("click", () => {
    void beginInstall();
  });

  btnBrowse.addEventListener("click", async () => {
    try {
      const res = await invoke("pick_install_dir", {
        current: inputInstallDir.value.trim() || initData?.default_install_dir || "",
      });
      if (res && res.path) {
        inputInstallDir.value = res.path;
        updateDirProbeUI(res);
      }
    } catch {}
  });

  inputInstallDir.addEventListener("input", () => {
    if (probeTimer) clearTimeout(probeTimer);
    probeTimer = setTimeout(async () => {
      try {
        const probe = await invoke("probe_install_dir", {
          path: inputInstallDir.value,
        });
        updateDirProbeUI(probe);
      } catch {}
    }, 180);
  });

  btnUninstallNow.addEventListener("click", () => {
    void beginUninstall();
  });

  btnUninstallCancel.addEventListener("click", () => {
    void invoke("close_setup");
  });

  async function bootstrap() {
    initData = await invoke("get_setup_init");

    const isDark = initData.theme === "dark";
    shell.classList.toggle("is-dark", isDark);
    shell.classList.toggle("is-light", !isDark);
    versionBadge.textContent = `v${initData.version}`;

    inputInstallDir.value = initData.default_install_dir;
    chkDesktop.checked = Boolean(initData.desktop_shortcut);
    chkAutostart.checked = Boolean(initData.autostart);
    chkLaunch.checked = Boolean(initData.launch_after);
    chkKeepData.checked = Boolean(initData.keep_data);

    updateDirProbeUI({
      path: initData.default_install_dir,
      free_bytes: initData.free_bytes,
      requires_elevation: initData.requires_elevation,
      valid: true,
      error: null,
    });

    await listen("setup-progress", (ev) => {
      const p = ev.payload;
      if (!p) return;
      if (p.error) {
        busy = false;
        btnClose.classList.remove("hidden");
        setProgress(p.progress || 12, p.status || "操作未能完成", true);
        progressError.textContent = p.error;
        progressError.classList.remove("hidden");
        btnProgressPrimary.textContent =
          initData.mode === "uninstall" ? "重试卸载" : "重试";
        btnProgressSecondary.textContent = "关闭";
        btnProgressPrimary.onclick = () =>
          initData.mode === "uninstall" ? void beginUninstall() : void beginInstall();
        btnProgressSecondary.onclick = () => void invoke("close_setup");
        progressActions.classList.remove("hidden");
        return;
      }

      setProgress(p.progress, p.status, false);

      if (p.done && !p.auto_launching) {
        busy = false;
        btnClose.classList.remove("hidden");
        if (initData.mode === "uninstall") {
          btnProgressPrimary.textContent = "完成";
          btnProgressPrimary.onclick = () => void invoke("close_setup");
          btnProgressSecondary.classList.add("hidden");
          progressActions.classList.remove("hidden");
        } else {
          btnProgressPrimary.textContent = "立即打开 Qlink";
          btnProgressPrimary.onclick = () => void invoke("launch_qlink_and_exit");
          btnProgressSecondary.textContent = "完成";
          btnProgressSecondary.classList.remove("hidden");
          btnProgressSecondary.onclick = () => void invoke("close_setup");
          progressActions.classList.remove("hidden");
        }
      }
    });

    if (initData.mode === "uninstall") {
      if (initData.auto_start) {
        void beginUninstall();
      } else {
        showOnly(viewUninstall);
      }
      return;
    }

    if (initData.mode === "update" || initData.auto_start) {
      void beginInstall();
      return;
    }

    // Manual install mode
    if (initData.existing_installed) {
      const prevVer = initData.existing_version ? ` v${initData.existing_version}` : "";
      installSubtitle.textContent = `检测到已安装 Qlink${prevVer}，将自动覆盖升级`;
      btnInstallNow.textContent = "立即更新";
    } else {
      installSubtitle.textContent = "高速低延迟远程桌面 · 极简安装即刻使用";
      btnInstallNow.textContent = "一键安装";
    }
    showOnly(viewInstall);
  }

  void bootstrap();
})();
