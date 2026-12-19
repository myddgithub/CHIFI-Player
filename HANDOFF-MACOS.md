# CHIFI · macOS 本机打包交接（给 Mac Build / CLI）

云端 Linux **不能**打 `.app`。本机 Mac 负责：装工具 → 编译打包 → 上传 GitHub Release。

| 项 | 值 |
| --- | --- |
| 仓库 | `https://github.com/myddgithub/CHIFI-Studio`（公开） |
| 分支 | `main` |
| 工程目录 | 仓库根目录 |
| 当前版本 | **0.2.8**（Cargo.toml） |
| 历史 Windows 包 | 仍在私有库 [mypy `hifi-player-v0.2.7`](https://github.com/myddgithub/mypy/releases/tag/hifi-player-v0.2.7)，仅有 `CHIFI-windows-x64.zip`。新包发到本仓库。 |
| 来源 | 从 [myddgithub/mypy](https://github.com/myddgithub/mypy) 的 `cursor/hifi-player-macos-cfd3` 拆出（[PR #3](https://github.com/myddgithub/mypy/pull/3)） |

**当前卡点（用户已复现）：** 仓库已 clone，分支已切换，但本机没有 `rustup` → `pack-macos.sh --all` 失败，因而没有 `dist/CHIFI-*.zip`。

---

## 0. 你现在在哪

若终端已经在本仓库根目录（常见路径 `~/src/chifi-player`），**跳过克隆**，从第 1 步装 Rust 开始。

若还没有仓库：

```bash
mkdir -p ~/src && cd ~/src
git clone https://github.com/myddgithub/CHIFI-Studio.git
cd chifi-player
```

---

## 1. 安装前提（一次性）

### 1.1 Xcode 命令行工具

```bash
xcode-select -p || xcode-select --install
```

弹出窗口装完再继续。

### 1.2 Rust（缺这个就会报 `rustup: command not found`）

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"
rustc --version
rustup --version
```

新开一个终端也行；确认 `which rustup` 有输出。

### 1.3（可选）双架构交叉编译目标

`./packaging/pack-macos.sh --all` 会自己 `rustup target add`。若想先装好：

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
```

Apple Silicon 上编 x86_64 需要系统能交叉链接（一般 CLT 即可）。

### 1.4 上传用的 `gh`（打完 zip 再装也行）

```bash
brew install gh
gh auth login
# 选 GitHub.com → HTTPS → 登录 myddgithub（或对本仓库有写权限的账号）
gh release view hifi-player-v0.2.7 --repo myddgithub/mypy   # 历史 Windows 包仍在私有库
```

---

## 2. 打包（本机）

在仓库根目录：

```bash
source "$HOME/.cargo/env"   # 若本终端还没有 rustup
git pull
./packaging/pack-macos.sh --all
ls -lh dist/CHIFI-Studio-macos-*.zip
```

成功应看到：

- `dist/CHIFI-Studio-macos-arm64.zip`（内含 `CHIFI Studio.app`）
- `dist/CHIFI-Studio-macos-x86_64.zip`

只要本机架构一个包时，可去掉 `--all`：

```bash
./packaging/pack-macos.sh
```

首次 `cargo build --release` 可能要十几分钟，属正常。

---

## 3. 上传 Release

当前源码是 **0.2.8**。推荐发新 tag，避免和 Windows 0.2.7 混版本：

```bash
./packaging/release-local.sh hifi-player-v0.2.8
```

若坚持补到现有 0.2.7 页面（zip 内版本号仍会是 0.2.8）：

```bash
./packaging/release-local.sh hifi-player-v0.2.7
```

手动上传备选：

```bash
gh release upload hifi-player-v0.2.8 --repo myddgithub/CHIFI-Studio --clobber dist/CHIFI-macos-*.zip
# 若 tag 还不存在：
# gh release create hifi-player-v0.2.8 --repo myddgithub/CHIFI-Studio --title "CHIFI 0.2.8" --generate-notes dist/CHIFI-macos-*.zip
```

打开页面确认资产：https://github.com/myddgithub/CHIFI-Studio/releases

---

## 4. 验收

1. 解压 `CHIFI-Studio-macos-arm64.zip`（Apple Silicon）或 x86_64（Intel）
2. 打开 `CHIFI Studio.app`；若「已损坏」：`xattr -cr "/解压路径/CHIFI Studio.app"`
3. 能播本地 PCM；资料库目录：`~/Library/Application Support/HiFiPlayer/`
4. macOS **没有** WASAPI 独占 / ASIO；输出是 CoreAudio 共享（设计如此）

---

## 5. 常见失败

| 现象 | 处理 |
| --- | --- |
| `rustup: command not found` | 做第 1.2，然后 `source ~/.cargo/env` |
| `Failed to connect to 127.0.0.1 port 1082`（下 crate 失败） | 本机代理没开。先 `unset http_proxy https_proxy HTTP_PROXY HTTPS_PROXY all_proxy ALL_PROXY`，或关掉终端代理插件；Apple Silicon 可先不要 `--all`，只打 arm64 |
| `No dist/CHIFI-*.zip` | 先让 `pack-macos.sh` 成功，再跑 `release-local.sh` |
| `不是 git 仓库` | 在家目录跑了命令；先 `cd` 进 clone |
| `gh` 401 / 无法上传 | `gh auth login`，确认账号对 `myddgithub/CHIFI-Studio` 有写权限 |
| 编译缺 SDK / linker | `xcode-select --install`，装完重开终端 |
| 只要本机芯片包 | 用 `./packaging/pack-macos.sh`（不要 `--all`） |

---

## 6. 不要做

- 不要在普通 push 上自动跑 Actions。推送 `hifi-player-v*` 会在公开库上构建 Windows、Windows ASIO、macOS arm64 与 Intel 并发布 Release。不要在私有库 mypy 上恢复自动构建（旧自动构建曾触发 spending limit）。
- 不要在云端 Linux 上打 macOS `.app`
- 不要改资料库目录名（继续用 `HiFiPlayer`）

短交接入口：同目录 `HANDOFF-LOCAL.md`。完整历史：项目 Agent Store `docs/hifi-player-local-cli-handoff.md`。
