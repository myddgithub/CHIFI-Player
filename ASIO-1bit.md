# 在别的 Windows 上使用 ASIO 1-bit

日常安装包里的 `CHIFI Player.exe` 没有编进 ASIO。把它拷到任何 Windows 电脑，都只会走 DoP，日志是 `ASIO native not in this build`。

能做 ASIO 原生 1-bit 的，是用 Steinberg ASIO SDK 另编的程序。发布页另外提供 `CHIFI-Player-<版本>-windows-x64-asio.zip`（本机构建，文件名形如 `CHIFI Player <版本> ASIO.exe`）；日常包仍是 ASIO 桩。把它拷到别的 **64 位 Windows** 即可。对方电脑不用再安装 ASIO SDK，SDK 只在编译这一份 exe 时需要。

Release 里的 `CHIFI-Player-<版本>-windows-x64.zip` 是日常包（ASIO 桩），解压后的 `CHIFI Player <版本>.exe` 不含 ASIO。不要用 ASIO 程序覆盖那个日常包。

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

ASIO 版既可以本机 Windows 编译（推荐，见下），也可以交给 GitHub Actions：工作流的 `build-windows-asio` 任务会在构建时下载 Steinberg ASIO SDK 2.3.3，并使用 runner 自带的 LLVM，产出 `CHIFI-Player-<版本>-windows-x64-asio.zip`。不带 ASIO 的日常包仍会在日志里写 `ASIO native not in this build` 并走 DoP。源码在公开仓库分支 `chifi-player-split`。

编译机需要：

- 64 位 Windows
- Rust 的 MSVC 工具链，`cargo` 可以直接运行
- Visual Studio Build Tools，带「使用 C++ 的桌面开发」。编译前先执行本机的 `vcvars64.bat`，让 `cl.exe` 进入当前终端。已经编过的一台机器用的是 `C:\Program Files (x86)\Microsoft Visual Studio\18\BuildTools\VC\Auxiliary\Build\vcvars64.bat`。别的机器用自己的 `vcvars64.bat`
- Steinberg ASIO SDK 2.3.4。它不在 Git 仓库里。已有的一份在 `D:\SDKs\ASIO-SDK_2.3.4`，压缩包是 `D:\SDKs\ASIO-SDK_2.3.4_2025-10-15.zip`。另一台电脑没有的话，把这个目录或 zip 拷过去

`CPAL_ASIO_DIR` 必须指到里面有 `common\asio.h` 的那一层。已编过的机器上是：

`D:\SDKs\ASIO-SDK_2.3.4\ASIOSDK`

指到外面的 `D:\SDKs\ASIO-SDK_2.3.4` 会找不到 `asio.h`。`构建说明.txt` 第四节写的就是外面这一层，按它设置会编出空壳。`cargo build` 仍然成功，但日志会出现 `ASIO native requested but CPAL_ASIO_DIR/asio.h missing — stub linked`。那样的 exe 不是 ASIO。

有 LLVM，并且 `LIBCLANG_PATH` 指向含 `libclang.dll` 的目录时，在仓库根目录执行：

```powershell
cmd /c "call `"C:\Program Files (x86)\Microsoft Visual Studio\18\BuildTools\VC\Auxiliary\Build\vcvars64.bat`" && set CPAL_ASIO_DIR=D:\SDKs\ASIO-SDK_2.3.4\ASIOSDK && set LIBCLANG_PATH=D:\SDKs\LLVM\bin && cargo build --release --features asio"
```

已编过的机器上，`C:\Program Files\LLVM\bin` 里没有 `libclang.dll`，实际用的是 `D:\SDKs\LLVM\bin`（LLVM 18.1.8）。别的机器改成自己的路径。

没有 LLVM 时不要加 `--features asio`，改用：

```powershell
cmd /c "call `"C:\Program Files (x86)\Microsoft Visual Studio\18\BuildTools\VC\Auxiliary\Build\vcvars64.bat`" && set CPAL_ASIO_DIR=D:\SDKs\ASIO-SDK_2.3.4\ASIOSDK && set HIFI_ASIO_NATIVE=1 && cargo build --release"
```

成功时，编译日志里要有 `ASIO native DSD shim against ...\common`，或者 `compiling SDK host objects (HIFI_ASIO_NATIVE)`。产物是 `target\release\hifi_player.exe`。不要用它覆盖日常 zip 里的 `CHIFI Player.exe`。

播放端另外要有能输出 DSD 的 ASIO 驱动（索尼耳放是 Sony ASIO driver）。那是运行条件，不是编译条件。

