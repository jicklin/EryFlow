# 内置键鼠引擎与第三方组件

EryFlow 通过独立进程运行未经修改的 Deskflow 1.27.0 命令行引擎。Windows 便携包只包含引擎及其运行所需的组件；macOS 将官方应用包作为内部辅助组件嵌入。两者均不要求用户另装 Deskflow。

- [Deskflow v1.27.0 发布文件与对应源代码](https://github.com/deskflow/deskflow/releases/tag/v1.27.0)
- [Deskflow v1.27.0 源代码归档](https://github.com/deskflow/deskflow/archive/refs/tags/v1.27.0.tar.gz)
- Deskflow 以 GPL-2.0-only 加 OpenSSL 链接例外授权。保留官方引擎包中的 `LICENSE`、`LICENSE_EXCEPTION` 及其他许可证文件；发布时遵守二进制和运行库各自的再分发条件。
- 构建所用 Rust 依赖及其版本见 `Cargo.lock`。Windows 发布包中可能包含由 Visual Studio 提供的可再分发 VC++ 运行库。
- This software is based in part on the work of the Independent JPEG Group.
