# 本地 CLI / Build 交接（HiFi Player）

完整说明也在 Cursor 项目 Agent Store：`docs/hifi-player-local-cli-handoff.md`。

## 立刻要做

分支：`cursor/hifi-player-macos-cfd3`（版本 **0.1.48**）

```powershell
cd 音频播放器\hifi-player-windows
.\packaging\pack-windows.ps1
# 可选发版：
.\packaging\release-local.ps1 -Tag hifi-player-v0.1.48
```

产物：`dist\HiFiPlayer-windows-x64\HiFiPlayer.exe`

## 验收

播放中 ←/→ 微调、↑/↓ 音量；点过音量条后方向键仍有效。空格播放/暂停。

## 注意

- 私有库不要自动跑 GitHub Actions（会扣费）；CI 仅手动。
- `0.1.46` Release 已有可听包，但**没有**方向键修复；修复在本分支 0.1.48 源码里。
