(function () {
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;

  const host = document.getElementById("app");
  const brandIcon = document.getElementById("brand-icon");
  const btnClose = document.getElementById("btn-close");
  const versionBadge = document.getElementById("version-badge");
  const headerSubtitle = document.getElementById("header-subtitle");
  const headerBadge = document.getElementById("header-badge");

  const viewInstall = document.getElementById("view-install");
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
  const progressTrack = document.querySelector(".setup-track");
  const progressError = document.getElementById("progress-error");
  const progressMetaRow = document.getElementById("progress-meta-row");
  const progressMeta = document.getElementById("progress-meta");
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

  function setProgress(pct, statusText, isError, isDone) {
    const safePct = Math.max(6, Math.min(100, Math.round(pct)));
    progressFill.style.width = `${safePct}%`;
    progressFill.classList.toggle("is-error", Boolean(isError));
    progressFill.classList.toggle("is-ready", Boolean(isDone && !isError));
    if (progressTrack) {
      progressTrack.setAttribute("aria-valuenow", String(safePct));
    }
    if (statusText) {
      headerSubtitle.textContent = statusText;
      progressMeta.textContent = statusText;
    }
    headerBadge.classList.remove("hidden", "is-error", "is-ready");
    if (isError) {
      headerBadge.textContent = "失败";
      headerBadge.classList.add("is-error");
    } else if (isDone || safePct >= 100) {
      headerBadge.textContent = "完成";
      headerBadge.classList.add("is-ready");
    } else {
      headerBadge.textContent = `${safePct}%`;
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
      pathHint.textContent = "该目录需管理员权限 (UAC)";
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
    await invoke("resize_setup_window", { height: open ? 324 : 192 }).catch(() => {});
  }

  async function beginInstall() {
    if (busy || !pathValid) return;
    busy = true;
    btnClose.classList.add("hidden");
    progressError.classList.add("hidden");
    progressActions.classList.add("hidden");
    progressMetaRow.classList.remove("hidden");

    if (customOpen) {
      await setCustomDrawerOpen(false);
    }
    showOnly(viewProgress);
    const startPct = initData?.initial_progress || 10;
    const isUpdate = initData?.mode === "update" || initData?.existing_installed;
    setProgress(
      startPct,
      isUpdate ? "正在更新 Qlink" : "正在安装 Qlink",
      false,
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
        setProgress(startPct, "等待管理员授权", false, false);
      }
    } catch (err) {
      busy = false;
      btnClose.classList.remove("hidden");
      if (initData?.mode === "install") {
        headerBadge.classList.add("hidden");
        showOnly(viewInstall);
        pathHint.textContent = String(err);
        pathHint.classList.add("is-error");
        pathHint.classList.remove("hidden");
        if (!customOpen) await setCustomDrawerOpen(true);
      } else {
        setProgress(startPct, "更新未能完成", true, false);
        progressMetaRow.classList.add("hidden");
        progressError.textContent = String(err);
        progressError.classList.remove("hidden");
        btnProgressPrimary.textContent = "重试更新";
        btnProgressSecondary.textContent = "关闭";
        btnProgressSecondary.classList.remove("hidden");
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
    progressMetaRow.classList.remove("hidden");
    showOnly(viewProgress);
    setProgress(12, "正在卸载 Qlink", false, false);

    try {
      const res = await invoke("start_uninstall", {
        req: { keep_data: Boolean(chkKeepData.checked) },
      });
      if (res === "elevating") {
        setProgress(12, "等待管理员授权", false, false);
      }
    } catch (err) {
      busy = false;
      btnClose.classList.remove("hidden");
      setProgress(12, "卸载未能完成", true, false);
      progressMetaRow.classList.add("hidden");
      progressError.textContent = String(err);
      progressError.classList.remove("hidden");
      btnProgressPrimary.textContent = "重试卸载";
      btnProgressSecondary.textContent = "关闭";
      btnProgressSecondary.classList.remove("hidden");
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

  function revealSetupWindow() {
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        void invoke("show_setup_window").catch(() => {});
      });
    });
  }

  async function bootstrap() {
    try {
      initData = await invoke("get_setup_init");

      const isDark = initData.theme === "dark";
      host.classList.toggle("is-dark", isDark);
      host.classList.toggle("is-light", !isDark);
      if (brandIcon) {
        brandIcon.src = isDark ? "./qlink-logo-dark.png" : "./qlink-logo-light.png";
      }
      versionBadge.textContent = initData.version ? `v${initData.version}` : "";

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
          setProgress(p.progress || 12, p.status || "操作未能完成", true, false);
          progressMetaRow.classList.add("hidden");
          progressError.textContent = p.error;
          progressError.classList.remove("hidden");
          btnProgressPrimary.textContent =
            initData.mode === "uninstall" ? "重试卸载" : "重试";
          btnProgressSecondary.textContent = "关闭";
          btnProgressSecondary.classList.remove("hidden");
          btnProgressPrimary.onclick = () =>
            initData.mode === "uninstall" ? void beginUninstall() : void beginInstall();
          btnProgressSecondary.onclick = () => void invoke("close_setup");
          progressActions.classList.remove("hidden");
          return;
        }

        setProgress(p.progress, p.status, false, Boolean(p.done));

        if (p.done && !p.auto_launching) {
          busy = false;
          btnClose.classList.remove("hidden");
          progressMetaRow.classList.add("hidden");
          if (initData.mode === "uninstall") {
            btnProgressPrimary.textContent = "完成";
            btnProgressPrimary.onclick = () => void invoke("close_setup");
            btnProgressSecondary.classList.add("hidden");
            progressActions.classList.remove("hidden");
          } else {
            btnProgressPrimary.textContent = "打开 Qlink";
            btnProgressPrimary.onclick = () => {
              void invoke("launch_qlink_and_exit").catch((err) => {
                progressError.textContent = `启动 Qlink 失败：${String(err)}`;
                progressError.classList.remove("hidden");
              });
            };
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
          headerSubtitle.textContent = "确认从当前电脑卸载 Qlink？";
          showOnly(viewUninstall);
        }
        return;
      }

      if (initData.mode === "update" || initData.auto_start) {
        void beginInstall();
        return;
      }

      if (initData.existing_installed) {
        const prevVer = initData.existing_version ? ` v${initData.existing_version}` : "";
        headerSubtitle.textContent = `已安装${prevVer}，将覆盖更新`;
        btnInstallNow.textContent = "立即更新";
      } else {
        headerSubtitle.textContent = "高速低延迟远程桌面";
        btnInstallNow.textContent = "一键安装";
      }
      showOnly(viewInstall);
    } catch (err) {
      busy = false;
      btnClose.classList.remove("hidden");
      showOnly(viewProgress);
      setProgress(12, "安装程序初始化失败", true, false);
      progressMetaRow.classList.add("hidden");
      progressError.textContent = String(err || "无法连接安装核心服务");
      progressError.classList.remove("hidden");
      btnProgressPrimary.textContent = "重试";
      btnProgressSecondary.textContent = "关闭";
      btnProgressSecondary.classList.remove("hidden");
      btnProgressPrimary.onclick = () => void bootstrap();
      btnProgressSecondary.onclick = () => void invoke("close_setup");
      progressActions.classList.remove("hidden");
    } finally {
      revealSetupWindow();
    }
  }

  void bootstrap();
})();
