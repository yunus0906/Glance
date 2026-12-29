function renderToggle(button, active, label) {
  button.setAttribute("aria-pressed", String(active));
  button.setAttribute("aria-label", label);
  button.title = label;
}

export async function bindWindowControls(invoke, settings) {
  const pin = document.querySelector("#pin-btn");
  const maximize = document.querySelector("#maximize-btn");
  const alert = document.querySelector("#window-error");
  let errorTimer;

  function showError(action, error) {
    clearTimeout(errorTimer);
    alert.textContent = `${action}失败：${error?.message || error}`;
    alert.hidden = false;
    errorTimer = setTimeout(() => { alert.hidden = true; }, 4000);
  }

  function renderPin() {
    const pinned = settings.pinOnTop;
    renderToggle(pin, pinned, pinned ? "取消置顶" : "置顶窗口");
  }

  let pinQueue = Promise.resolve();
  renderPin();
  pin.addEventListener("click", () => {
    pinQueue = pinQueue.then(async () => {
      const pinned = !settings.pinOnTop;
      await invoke("set_pin_on_top", { pinned });
      settings.pinOnTop = pinned;
      renderPin();
      alert.hidden = true;
    }).catch(error => showError("切换置顶", error));
  });

  let metricsSeq = 0;
  let resizeTimer;
  async function refreshMetrics() {
    const seq = ++metricsSeq;
    try {
      const metrics = await invoke("main_window_metrics");
      if (seq !== metricsSeq) return;
      renderToggle(maximize, metrics.maximized, metrics.maximized ? "还原" : "最大化");
      return metrics;
    } catch (error) {
      if (seq === metricsSeq) showError("读取窗口状态", error);
    }
  }

  const metrics = await refreshMetrics();
  const customTitlebar = metrics?.custom_titlebar ?? /Windows/i.test(navigator.userAgent);
  if (!customTitlebar) {
    pin.classList.remove("titlebar-button");
    document.querySelector(".header-right").prepend(pin);
    document.querySelector("#window-titlebar").remove();
    return;
  }

  document.body.classList.add("has-custom-titlebar");
  document.querySelector("#minimize-btn").addEventListener("click", () => {
    invoke("control_main_window", { action: "minimize" }).catch(error => showError("最小化", error));
  });
  document.querySelector("#close-btn").addEventListener("click", () => {
    invoke("control_main_window", { action: "close" }).catch(error => showError("关闭窗口", error));
  });
  maximize.addEventListener("click", async () => {
    metricsSeq++;
    clearTimeout(resizeTimer);
    maximize.disabled = true;
    try {
      await invoke("control_main_window", { action: "toggle_maximize" });
      clearTimeout(resizeTimer);
      await refreshMetrics();
    } catch (error) {
      showError(maximize.title, error);
    } finally {
      maximize.disabled = false;
    }
  });
  window.addEventListener("resize", () => {
    metricsSeq++;
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(refreshMetrics, 60);
  });
}
