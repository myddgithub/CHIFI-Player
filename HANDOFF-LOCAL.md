# 本地 CLI / Build 交接（含 B / C 规划摘要）

云端已收工。完整版（优先级与验收）：项目 Agent Store  
`docs/hifi-player-local-cli-handoff.md`

## 立刻

```powershell
cd 音频播放器\hifi-player-windows
.\packaging\pack-windows.ps1
.\packaging\release-local.ps1 -Tag hifi-player-v0.1.48
```

验收：0.1.48；空格；←/→；↑/↓；**点过音量条后方向键仍有效**。不要跑付费 Actions。

## B 档

**已做：** 休眠 WASAPI 恢复、快捷键、拖放入库、ReplayGain、SMTC、本机打包脚本、方向键焦点修复（0.1.48）。

**还可做（P1/P2）：** M3U、睡眠定时/队列、输出设备选择、热插拔、大库性能、托盘/MSI。  
媒体键/快捷键/拖放/RG 的「抬一档」三项源码已完成，缺 0.1.48 包。

## C 档（讨论过、未立项）

先收口 B，再开 C（建议 0.2.x）。柱子：① Exclusive PCM + ASIO 1-bit 收尾 ② UPnP Renderer/Chromecast ③ 资料库 M3U/CUE/Profiles ④ 品牌改 C。  
立项时写入 `设计说明.txt`；第一根建议 Exclusive PCM。  
Bit-perfect / Renderer 等不要塞进 B。

分支：`cursor/hifi-player-macos-cfd3` · PR #3
