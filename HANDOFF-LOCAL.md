# 本地 CLI / Build 交接（含 B / C 规划摘要）

云端已收工。完整版（优先级与验收）：项目 Agent Store  
`docs/hifi-player-local-cli-handoff.md`

## 立刻

0.1.54 托盘已验收。0.2.0 做 C 档第一根：Exclusive PCM（本机打包，不要跑付费 Actions）。
其余三根未开始：ASIO 1-bit 收尾、UPnP Renderer/Chromecast、资料库 CUE/Profiles、品牌改名。见 `设计说明.txt`。

验收（0.2.0）：不勾选时播放和 0.1.54 一样。勾选「优先 WASAPI 独占」后，PCM 在所选设备上按文件采样率尝试独占；失败时状态栏说明并继续用共享模式。音量条仍控制响度。DoP 进行中不切这条路径。

## B 档

**已做：** 休眠 WASAPI 恢复、快捷键、拖放入库、ReplayGain、SMTC、本机打包脚本、方向键焦点修复（0.1.48）、M3U 打开/保存（0.1.49）、睡眠定时与播放队列（0.1.50）、输出设备选择（0.1.51）、输出热插拔（0.1.52）、大库性能（0.1.53）、托盘与当前用户 MSI（0.1.54）。

**还可做（P1/P2）：** 无。下一件是 C 档，需单独立项。

## C 档

当前是 0.2.0 的 Exclusive PCM。立项说明在 `设计说明.txt`。
未开始：① 里的 ASIO 1-bit 收尾 ② UPnP Renderer/Chromecast ③ 资料库 M3U/CUE/Profiles ④ 品牌改名。

分支：`cursor/hifi-player-macos-cfd3` · PR #3
