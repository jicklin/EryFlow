# EryFlow

EryFlow 是 Windows 和 macOS 的 Rust 原生桌面应用，不使用 Electron。发布包自带键鼠引擎、运行库和配置，不需要另装 Deskflow、Rust 或 Python。支持 Windows 10/11、macOS 13+。

## 快速上手

1. Windows 解压完整 ZIP 后打开 `EryFlow.exe`，不要单独移动 EXE。macOS 把 `EryFlow.app` 移到「应用程序」后启动。
2. 在两台电脑分别选择「主机 / Server」和「客户端 / Client」。给设备起不同的名字，例如 `main-pc` 和 `work-mac`。在两台机器的「设备与布局」复制各自的 SHA-256 指纹，通过可信渠道交换并核对。
3. 在主机的「设备与布局」添加客户端的**设备名和指纹**，放在主机旁边，例如 `(1, 0)` 是右侧。主机固定在 `(0, 0)`；不允许重叠或留下断点。客户端在「设置」填写**主机地址和主机指纹**。主机先启动，再启动客户端。
4. 鼠标移过配置的屏幕边缘即可切换键鼠。通过相反边缘或使用 `Ctrl + Alt + F12` 回主机。Mac 上可能需要同时按 `Fn` 才能用 F12。默认要求主机防火墙允许专用网络的 TCP `24800`（键鼠）和 `24801`（数据），客户端填写与主机一致的端口。建议仅在可信局域网内使用，不要将端口转发到公网。

## 功能开关

| 功能 | 主机设置 | 客户端设置 |
| --- | --- | --- |
| 全屏实时桌面 | 开启「切到客户端时…」，选择显示器 | 允许共享，并选择要共享的物理显示器 |
| 系统音频转发 | 开启播放，设置远程音量 | 开启「将本机系统音频发送给主机」 |
| 剪贴板同步 | 开启同步，选择类型和每条大小 | 各端分别开启同步并设置自己的过滤条件 |

- **全屏实时桌面**把选定客户端显示器的画面铺到主机选定显示器，继续使用 Deskflow 控制该客户端。切回、断开或画面超时会恢复主机本机桌面。这是全屏镜像，不是缩略图，也不会在客户端系统中创建可移动窗口进去的额外显示器。当前上限约 18 帧/秒，图像最长边 1920 像素，适合日常文档和终端，不面向游戏、受保护视频或色彩关键工作。连接与布局使用各台机器的整个桌面；客户端有多个物理屏时，鼠标也可以移到未镜像的屏幕。
- **系统音频**用 Windows WASAPI 回环或 macOS ScreenCaptureKit 采集，不使用麦克风。主机将已连接客户端的音频混合到默认输出；客户端本地声音不会自动静音。设备变更后如声音中断，请重启连接。
- **剪贴板**支持纯文本、HTML、PNG 图片，不传文件列表。主机中继同步，每端都有发送和接收限制，主机也可限制经过主机的类型和大小。默认仅本地记录，不同步、不覆盖系统剪贴板；需要自动覆盖时单独开启。历史可搜索、置顶、删除和双击复制；`Ctrl + Shift + V` 呼出，`↑` / `↓` 选择，`Enter` 复制，再回到目标应用粘贴。仅同步在线时的新剪贴板，不补发旧历史。剪贴板历史在本机保存，未加密；不要用它保存敏感内容，可以在设置中关闭历史并清空现有记录。
- **系统权限与冲突**：macOS 在「系统设置 → 隐私与安全性」中授权内置 Deskflow Core 的辅助功能（主机还可能需要输入监控）；客户端启用实时桌面或声音时，为 `EryFlow` 授予屏幕与系统音频录制。按系统提示重启应用。Windows 不控制 UAC 安全桌面、锁屏或更高权限窗口；如果电脑已在运行 Deskflow，请先停止原来的连接和服务（无需卸载），再启动 EryFlow 的键鼠连接。

## 从源码打包

打包在目标操作系统上执行。脚本在打包阶段获取 Deskflow 官方引擎或校验指定的官方存档，首次启动不下载任何内容。

- Windows（PowerShell，安装 Windows SDK、Visual Studio C++ Build Tools 和 Rust MSVC 工具链）：`pwsh -File scripts/package-windows.ps1`。可选 `-Architecture arm64`、`-EngineArchive <官方便携 ZIP>` 和 `-RuntimeDirectory <对应架构的 VC143 CRT 目录>`。结果在 `dist/EryFlow-windows-x64.zip` 或 `dist/EryFlow-windows-arm64.zip`。
- macOS（Xcode Command Line Tools、目标架构 Rust 标准库）：`bash scripts/package-macos.sh arm64` 或 `bash scripts/package-macos.sh x86_64`。`ERYFLOW_ENGINE_DMG` 可指向已下载的官方 DMG，`ERYFLOW_CODESIGN_IDENTITY` 可指定 Developer ID；默认本地临时签名，跨电脑分发前应做 Developer ID 签名和公证。结果在 `dist/`。
- 开发检查：`cargo check --locked`。调试时可通过 `ERYFLOW_ENGINE` 指向解包后的引擎绝对路径；Windows 同目录需有 `settings/Deskflow.conf` 使引擎处于便携模式。`ERYFLOW_DATA_DIR` 可指定独立数据目录。

见 `THIRD_PARTY.md` 了解键鼠引擎的版本、源代码和许可证。
