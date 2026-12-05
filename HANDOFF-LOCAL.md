# 本地 CLI / Build 交接（含 B / C 规划摘要）

云端已收工。完整版（优先级与验收）：项目 Agent Store  
`docs/hifi-player-local-cli-handoff.md`

## 立刻

0.1.52 已验收。0.1.53 已做大库性能（本机打包，不要跑付费 Actions）。

验收：播放时进度不再每几秒重写整个资料库；搜索和滚动不每帧重扫全部曲目；文件夹树不每帧复制。

## B 档

**已做：** 休眠 WASAPI 恢复、快捷键、拖放入库、ReplayGain、SMTC、本机打包脚本、方向键焦点修复（0.1.48）、M3U 打开/保存（0.1.49）、睡眠定时与播放队列（0.1.50）、输出设备选择（0.1.51）、输出热插拔（0.1.52）、大库性能（0.1.53）。

**还可做（P1/P2）：** 托盘/MSI。

## C 档（讨论过、未立项）

先收口 B，再开 C（建议 0.2.x）。柱子：① Exclusive PCM + ASIO 1-bit 收尾 ② UPnP Renderer/Chromecast ③ 资料库 M3U/CUE/Profiles ④ 品牌改 C。  
立项时写入 `设计说明.txt`；第一根建议 Exclusive PCM。  
Bit-perfect / Renderer 等不要塞进 B。

分支：`cursor/hifi-player-macos-cfd3` · PR #3
