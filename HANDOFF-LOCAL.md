# 本地 CLI / Build 交接（含 B / C 规划摘要）

云端已收工。完整版（优先级与验收）：项目 Agent Store  
`docs/hifi-player-local-cli-handoff.md`

## 立刻

0.1.52 已验收。0.1.53 已做大库性能。0.1.54 已做托盘与 MSI 脚本（本机打包，不要跑付费 Actions）。B 档收口。

验收（0.1.54）：点关闭收到托盘并继续播放；托盘可以显示、播放/暂停、上一首/下一首；只有退出才结束。MSI 脚本指向 GNU release exe。

## B 档

**已做：** 休眠 WASAPI 恢复、快捷键、拖放入库、ReplayGain、SMTC、本机打包脚本、方向键焦点修复（0.1.48）、M3U 打开/保存（0.1.49）、睡眠定时与播放队列（0.1.50）、输出设备选择（0.1.51）、输出热插拔（0.1.52）、大库性能（0.1.53）、托盘与当前用户 MSI（0.1.54）。

**还可做（P1/P2）：** 无。下一件是 C 档，需单独立项。

## C 档（讨论过、未立项）

先收口 B，再开 C（建议 0.2.x）。柱子：① Exclusive PCM + ASIO 1-bit 收尾 ② UPnP Renderer/Chromecast ③ 资料库 M3U/CUE/Profiles ④ 品牌改 C。  
立项时写入 `设计说明.txt`；第一根建议 Exclusive PCM。  
Bit-perfect / Renderer 等不要塞进 B。

分支：`cursor/hifi-player-macos-cfd3` · PR #3
