# 在别的 Windows 上使用 ASIO 1-bit

日常安装包里的 `CHIFI Studio.exe` 没有编进 ASIO。把它拷到任何 Windows 电脑，都只会走 DoP，日志是 `ASIO native not in this build`。

能做 ASIO 原生 1-bit 的，是用 Steinberg ASIO SDK 另编的程序。发布页另外提供 `CHIFI-Studio-<版本>-windows-x64-asio.zip`（本机构建，文件名形如 `CHIFI Studio <版本> ASIO.exe`）；日常包仍是 ASIO 桩。把它拷到别的 **64 位 Windows** 即可。对方电脑不用再安装 ASIO SDK，SDK 只在编译这一份 exe 时需要。

Release 里的 `CHIFI-Studio-<版本>-windows-x64.zip` 是日常包（ASIO 桩），解压后的 `CHIFI Studio <版本>.exe` 不含 ASIO。不要用 ASIO 程序覆盖那个日常包。

## 对方电脑要满足的条件

- 已经安装能输出 DSD 的 ASIO 驱动。索尼耳放使用 Sony Portable Headphone Amplifier Driver 2.23.2 注册的 **Sony ASIO driver**。64 位驱动文件是 `C:\Program Files\Sony\Headphone_Amplifier\sonyphaasio_x64.dll`。
- 只装了微软通用 USB 音频的电脑不行。那种设备名是「扬声器 (PHA-3)」，没有 Sony。它没有 ASIO 驱动，也不能按 24-bit 独占打开 DoP。
- 只有 ASIO4ALL 也不行。ASIO4ALL 只有 PCM，不能送原生 1-bit。
- 音源是立体声 DSF，或立体声 SACD ISO。DFF、多声道和 DST 压缩不走 ASIO 1-bit。未压缩的立体声 DFF 可以走 DoP。
- 设置里「DSD 输出」选 **ASIO 原生 1-bit**。输出设备选名称里带 Sony 的那一项，例如「扬声器 (Sony PHA-3)」。
- 设置写在每台电脑自己的 `%APPDATA%\HiFiPlayer`，不会跟着 exe 过去。换电脑后要重新选择输出设备和 DSD 方式。

## 怎样确认已经是 ASIO 1-bit

`%APPDATA%\HiFiPlayer\engine.log` 里有：

```
playing ok ASIO native sr=2822400
```

2822400 Hz 是 DSD64。右下角会显示设备名和 `2822400 Hz`。耳放三灯全亮只说明它收到了 DSD，DoP（176400 Hz）也会这样，不能单凭灯来判断。

DoP 和 ASIO 直出都不使用播放器里的音量和均衡，音量用耳放旋钮。关掉窗口只是收到托盘，托盘里的「退出」才结束程序。

SACD ISO 先读约 2 秒再开声，其余边读边播。DSF 仍是整首读完再开声。

## 本地编译

ASIO 版既可以本机 Windows 编译（推荐，见下），也可以交给 GitHub Actions：工作流的 `build-windows-asio` 任务会在构建时下载 Steinberg ASIO SDK 2.3.3，并使用 runner 自带的 LLVM，产出 `CHIFI-Studio-<版本>-windows-x64-asio.zip`。不带 ASIO 的日常包仍会在日志里写 `ASIO native not in this build` 并走 DoP。源码在公开仓库分支 `chifi-player-split`。

编译机需要：

- 64 位 Windows
- Visual Studio Build Tools，带「使用 C++ 的桌面开发」（`cl.exe` + Windows SDK）
- Rust 的 MSVC 工具链：`rustup toolchain install stable-x86_64-pc-windows-msvc`
- 含 `libclang.dll` 的 LLVM（bindgen 需要）。本机放在 `C:\Users\edwar\.local\toolchains\libclang`
- Steinberg ASIO SDK 2.3.4，放在 `D:\SDKs\ASIO-SDK_2.3.4`（`CPAL_ASIO_DIR` 指向含 `common\asio.h` 的那一层）

在仓库根目录执行：

```powershell
.\build-asio.ps1
```

脚本会自动查找 SDK、`libclang.dll`、`vswhere`/`vcvars64.bat` 和 MSVC 工具链，然后用 MSVC 编译，产物是 `target-msvc\release\hifi_player.exe`。缺什么会直接给出提示。

手动执行等价于：

```powershell
cmd /c "call `"<VS>\VC\Auxiliary\Build\vcvars64.bat`" && set CPAL_ASIO_DIR=D:\SDKs\ASIO-SDK_2.3.4 && set LIBCLANG_PATH=<libclang 目录> && set CARGO_TARGET_DIR=target-msvc && cargo +stable-x86_64-pc-windows-msvc build --release --features asio"
```

没有 LLVM 时，bindgen 无法生成绑定；可以退回只编原生 1-bit（不链接 cpal 的 ASIO 主机）：

```powershell
cmd /c "call `"<VS>\VC\Auxiliary\Build\vcvars64.bat`" && set CPAL_ASIO_DIR=D:\SDKs\ASIO-SDK_2.3.4 && set HIFI_ASIO_NATIVE=1 && cargo build --release"
```

成功时，编译日志里要有 `ASIO native DSD shim against ...\common`，或者 `compiling SDK host objects (HIFI_ASIO_NATIVE)`。`--features asio` 的产物在 `target-msvc\release`，不要用它覆盖日常 zip 里的 `CHIFI Studio.exe`。

播放端另外要有能输出 DSD 的 ASIO 驱动（索尼耳放是 Sony ASIO driver）。那是运行条件，不是编译条件。

