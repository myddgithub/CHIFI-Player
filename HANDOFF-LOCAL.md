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

### macOS 发版（补到同一 0.2.7）

Windows zip 已在 [hifi-player-v0.2.7](https://github.com/myddgithub/mypy/releases/tag/hifi-player-v0.2.7)。云端 Linux **不能**打 `.app`。

**不要**在家目录 `~` 直接 `git checkout`——那里没有仓库。先克隆（或 `cd` 进已有 clone），再打包。

前提：已装 Xcode CLT、Rust（`curl https://sh.rustup.rs -sSf | sh`）、`gh` 且 `gh auth login` 能访问私有库。

```bash
# 1) 若还没有仓库：克隆到任意目录（示例用 ~/src）
mkdir -p ~/src && cd ~/src
git clone https://github.com/myddgithub/mypy.git
cd mypy

# 若以前克隆过，改成：cd ~/你的路径/mypy

# 2) 切到含 CHIFI mac 脚本的分支
git fetch origin
git checkout cursor/hifi-player-macos-cfd3
git pull

# 3) 打包并上传到已有 0.2.7（与 Windows zip 同页）
cd 音频播放器/hifi-player-windows
./packaging/pack-macos.sh --all
./packaging/release-local.sh hifi-player-v0.2.7
```

若 `git clone` 报 SSL / 网络失败：在 GitHub 网页下载该分支 ZIP，解压后进目录执行第 3 步；上传可用  
`gh release upload hifi-player-v0.2.7 --repo myddgithub/mypy --clobber dist/CHIFI-macos-*.zip`  
（需本机已 `gh auth login`）。

产物：`CHIFI-macos-arm64.zip`、`CHIFI-macos-x86_64.zip`（`CHIFI.app`）。资料库仍在 `~/Library/Application Support/HiFiPlayer/`。

## B 档

**已做：** 休眠 WASAPI 恢复、快捷键、拖放入库、ReplayGain、SMTC、本机打包脚本、方向键焦点修复（0.1.48）、M3U 打开/保存（0.1.49）、睡眠定时与播放队列（0.1.50）、输出设备选择（0.1.51）、输出热插拔（0.1.52）、大库性能（0.1.53）、托盘与当前用户 MSI（0.1.54）。

**还可做（P1/P2）：** 无。下一件是 C 档，需单独立项。

## C 档

当前是 0.2.8：Exclusive PCM、立体声 DoP、ASIO 1-bit 主机（日常包不链接）、UPnP 渲染器推送 / Chromecast、CUE 分轨、收听配置、品牌名 CHIFI，以及蓝牙音箱保持共享。立项说明在 `设计说明.txt`。
C 档五项都已落地。资料库目录没有改。

分支：`cursor/hifi-player-macos-cfd3` · PR #3
