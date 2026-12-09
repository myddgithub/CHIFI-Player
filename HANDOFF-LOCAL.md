# 本地 CLI / Build 交接（含 B / C 规划摘要）

云端已收工。完整版（优先级与验收）：项目 Agent Store  
`docs/hifi-player-local-cli-handoff.md`

## 立刻

0.1.54 托盘已验收。0.2.0 做 C 档第一根：Exclusive PCM（本机打包，不要跑付费 Actions）。
0.2.7 起窗口、托盘和安装目录叫 CHIFI。资料库仍在 `%APPDATA%\HiFiPlayer`。见 `设计说明.txt`。
0.2.8：蓝牙音箱不走 WASAPI 独占。新连上的蓝牙音箱会记成当前输出；切歌不再因为端点掉线回到电脑扬声器。

验收（0.2.0）：不勾选时播放和 0.1.54 一样。勾选「优先 WASAPI 独占」后，PCM 在所选设备上按文件采样率尝试独占；失败时状态栏说明并继续用共享模式。音量条仍控制响度。DoP 进行中不切这条路径。

0.2.1：混音采样率上也试 24-bit、float、16-bit。Xeo 2 蓝牙端点只接受 16-bit / 48 kHz 独占，ISO/DSD 因此可以打开独占。仍不调用 ASIO，不开始其余三根。

0.2.2：SACD ISO 等会转成 PCM 的 DSD，按下播放就走独占，不必等 Resume。DoP 的 DSF 仍先让出设备。

0.2.3：DSD 方式为 DoP 时，立体声/单声道 SACD ISO 也打包成 DoP，发到选中设备。多声道区仍转 PCM。原生 ASIO 1-bit 仍未做。

0.2.4：ASIO 原生 1-bit 收尾。有 SDK 的构建会 ASIOCreateBuffers，并在 bufferSwitch 里按 MSB/LSB 送 1-bit。立体声 DSF 和立体声 SACD ISO 可走这条；DFF 和多声道仍转 PCM。日常 zip 仍是 stub，继续走 DoP。不要对正在听的声卡调用 ASIOInit。

0.2.5：把本机普通音频推到 UPnP MediaRenderer（HTTP + AVTransport）。同一次扫描发现 Chromecast；对方要求设备认证时改回本机。SACD / DSD 仍在本机。未选推送时与 0.2.4 相同。

0.2.6：打开 CUE 后按分轨播放（同一文件内换标题，进度条是这一轨）。设置里的收听配置记住音量、均衡、输出设备、独占和 DSD 方式，不含曲目。M3U 仍是 0.1.49 的打开/保存。

0.2.7：窗口、托盘、顶栏和安装目录改叫 CHIFI。解压目录是 `dist\CHIFI-windows-x64\CHIFI.exe`。资料库仍读 `%APPDATA%\HiFiPlayer`。

0.2.8：蓝牙端点（BTHENUM / BTHHFENUM）跳过独占，改走共享。设备列表把 WASAPI 活动端点并进 cpal 名单。偏好设备短暂不在列表里时，打开前再等约一秒。新出现的蓝牙音箱写入当前输出。

### macOS 发版

**完整逐步交接（装 Rust → 打包 → 上传）：见同目录 [`HANDOFF-MACOS.md`](./HANDOFF-MACOS.md)。**

卡点：clone 已成功后若报 `rustup: command not found`，在 Mac 上先：

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"
cd ~/src/chifi-player   # 公开库 https://github.com/myddgithub/chifi-player ，按实际 clone 路径改
git pull
./packaging/pack-macos.sh --all
./packaging/release-local.sh hifi-player-v0.2.8
```

产物：`CHIFI-Player-macos-arm64.zip` / `CHIFI-Player-macos-x86_64.zip`（内含 `CHIFI Player.app`）。资料库：`~/Library/Application Support/HiFiPlayer/`。

## B 档

**已做：** 休眠 WASAPI 恢复、快捷键、拖放入库、ReplayGain、SMTC、本机打包脚本、方向键焦点修复（0.1.48）、M3U 打开/保存（0.1.49）、睡眠定时与播放队列（0.1.50）、输出设备选择（0.1.51）、输出热插拔（0.1.52）、大库性能（0.1.53）、托盘与当前用户 MSI（0.1.54）。

**还可做（P1/P2）：** 无。下一件是 C 档，需单独立项。

## C 档

当前是 0.2.21：播放器名 CHIFI Player。再次打开只停在上次曲目，不自动解码。找不到歌词时显示正在播放的采样率。SDK 程序对立体声 ISO 走 ASIO 1-bit。日常包改为 DoP 独占。在 0.2.9 改名之上，接上音高图、4 秒分页和普通音频边解边播。此前为 Exclusive PCM、立体声 DoP、ASIO 1-bit 主机（日常包不链接）、UPnP 渲染器推送 / Chromecast、CUE 分轨、收听配置，以及蓝牙音箱保持共享。立项说明在 `设计说明.txt`。
C 档五项都已落地。资料库目录没有改。

分支：`cursor/hifi-player-macos-cfd3` · PR #3
