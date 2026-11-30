// 启动时要不要检查更新，以及检查结果该不该打扰用户。
//
// 装好的应用每次启动都查一次。`tauri dev` 跑的是 Vite 开发服务器，不是用户
// 启动安装包；在那上面弹出「是否安装」会盖住正在改的界面，所以开发模式跳过。
// 手动「帮助 → 检查更新」不受这道门限制。
//
// 自动检查只在真有新版本时开口。没更新、断网、清单暂时拉不到，都保持安静，
// 避免每次打开都在菜单栏闪一行状态。手动检查则始终有回音。

/// `isDev` 为 true 时不自动检查。缺省（安装包里 Vite 把 DEV 编成 false，
/// 或调用方没传）要检查。
export function shouldAutoCheckOnStartup(isDev) {
  return isDev !== true;
}

/**
 * 把一次 updater `check()` 的结果收成界面该做的事。
 *
 *   "install-prompt" — 打开对话框，问要不要安装
 *   "up-to-date"     — 手动检查，且没有更新
 *   "failed"         — 手动检查，且检查抛错
 *   "silent"         — 自动检查，且没有值得说的事
 *
 * `update` 是插件返回的对象（无更新时为 null）。空版本号不当成新版本。
 */
export function classifyUpdateCheck({ automatic = false, update = null, error = null } = {}) {
  const version = update && update.version != null ? String(update.version).trim() : "";
  if (version) {
    const notes = update.body != null ? String(update.body).trim() : "";
    return {
      kind: "install-prompt",
      version,
      title: `发现新版本 v${version}，是否安装？`,
      body: notes || `当前版本可升级到 v${version}。`,
    };
  }
  if (error) return { kind: automatic ? "silent" : "failed" };
  return { kind: automatic ? "silent" : "up-to-date" };
}
