# 在别的 Windows 上使用 ASIO 1-bit

日常安装包里的 `CHIFI Player.exe` 没有编进 ASIO。把它拷到任何 Windows 电脑，都只会走 DoP，日志是 `ASIO native not in this build`。

能做 ASIO 原生 1-bit 的，是用 Steinberg ASIO SDK 另编的程序。这一版在 Release [hifi-player-v0.2.21](https://github.com/myddgithub/CHIFI-Player/releases/tag/hifi-player-v0.2.21) 里，文件名是 `CHIFI-Player-windows-x64-asio.zip`，解压后运行 `hifi_player-0.2.21-asio.exe`。把它拷到别的 **64 位 Windows** 即可。对方电脑不用再安装 ASIO SDK，SDK 只在编译这一份 exe 时需要。

同一页上的 `CHIFI-Player-windows-x64.zip` 仍是日常包，里面的 `CHIFI Player.exe` 没有 ASIO。不要用 ASIO 程序覆盖那个日常包。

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

编译方法见 `构建说明.txt` 第四节。`CPAL_ASIO_DIR` 要指到含 `common\asio.h` 的目录。
