# 本地 CLI / Build：后续全部由你完成

云端已收工。你这边 **build 成功、正在打包** —— 请独自做完下面几步。

## 1. 打完包

```powershell
cd 音频播放器\hifi-player-windows
.\packaging\pack-windows.ps1   # 若已在跑则等结束
```

产物：`dist\HiFiPlayer-windows-x64\HiFiPlayer.exe`

## 2. 发 Release 0.1.48

```powershell
.\packaging\release-local.ps1 -Tag hifi-player-v0.1.48
```

不要用 GitHub Actions（私有库扣费）。

## 3. 验收

- 版本 0.1.48  
- 空格暂停；←/→ 微调；↑/↓ 音量  
- **点过音量条后方向键仍有效**（0.1.48 修复点）

## 参考

分支 `cursor/hifi-player-macos-cfd3` · PR #3 · 完整交接见项目 Agent Store  
`docs/hifi-player-local-cli-handoff.md`
