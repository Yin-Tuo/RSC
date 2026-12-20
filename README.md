# RSC — Recording & Screen Capture

RSC 是一款面向 Windows 的轻量级屏幕录制与截图工具，使用 Rust 和原生 Win32 API 编写。  
它提供可调整的录制区域、悬浮工具栏、窗口吸附、摄像头悬浮窗、按键徽章、点击高亮、实时文字和特别说明等功能。

> A lightweight Windows screen recorder and screenshot tool built with Rust and Win32.

## 功能特性

- **区域录屏**：录制屏幕任意区域为 MP4，默认 30 fps、自动码率。
- **窗口吸附**：把录制区域吸附到目标窗口，跟随窗口移动和缩放；目标窗口被其他窗口遮挡时仍可继续录制该窗口。
- **截图**：一键保存当前区域为 PNG，可选装饰背景；支持框选截屏并复制到剪贴板。
- **声音**：系统声音 / 麦克风 / 系统 + 麦克风 / 静音，可在工具栏切换。
- **摄像头悬浮窗**：把摄像头画面作为悬浮窗叠加到录制画面中。
- **按键徽章**：在视频中显示当前按下的按键。
- **光标与点击高亮**：可选高亮鼠标指针、显示点击涟漪。
- **特别说明**：在录制画面边缘显示自定义文字，可调整位置与显示大小。
- **实时文字输入**：把录制区域变成文本框，输入的内容直接录进视频。
- **导出**：对已录制视频进行变速、分辨率压缩，或转换为 GIF。
- **界面语言**：支持简体中文和英文。
- **全局快捷键与系统托盘**：录制、暂停、停止和截图都有全局快捷键。

## 界面与按钮

启动 `rsc.exe` 后，屏幕中央会出现录制区域，下方显示悬浮工具栏。  
工具栏从左到右依次为：

| 按钮 | 功能 |
| --- | --- |
| Logo | 品牌标志，悬停显示版本 |
| Snap（吸附） | 把录制区域吸附到目标窗口 |
| Record（录制） | 开始录制 / 暂停 / 继续 |
| Stop（停止） | 停止录制并保存 |
| Shot（截图） | 保存截图；右键选择截图背景 |
| Camera（摄像头） | 打开或关闭摄像头悬浮窗 |
| Sound（声音） | 左键切换声音来源；右键选择具体来源 |
| Glow（高亮） | 打开或关闭光标与点击高亮 |
| Keys（按键） | 打开或关闭按键徽章 |
| Text（文字） | 进入或退出实时文字输入模式 |
| Strip（特别说明） | 左键开关特别说明；右键编辑内容 |
| Export（导出） | 打开导出窗口（变速 / 压缩 / GIF） |
| Folder（文件夹） | 打开视频输出文件夹 |
| Settings（设置） | 右键打开菜单：语言 / 快捷键 / 关于 |
| Close（关闭） | 退出程序 |

## 默认快捷键

| 操作 | 默认快捷键 |
| --- | --- |
| 开始录制 / 暂停后继续 | `F9` |
| 暂停 / 继续录制 | `F7` |
| 停止并保存 | `F10` |
| 截图 | `F8` |
| 框选截屏并复制到剪贴板 | `Alt+A` |

快捷键可在工具栏的「设置 → 快捷键」中修改，也可以在该窗口里重新录制按键组合。

## 使用说明

1. 运行 `rsc.exe`。
2. 拖动录制区域边框调整范围，拖动工具栏可移动其位置。
3. 点击「吸附」可把录制区域吸附到目标窗口。
4. 点击「录制」或按 `F9` 开始录制；录制中可暂停、继续，按 `F10` 停止并保存。
5. 右键点击截图、声音、特别说明或设置按钮，可打开对应的选项菜单。

## 输出与设置

视频与截图保存在 **`rsc.exe` 同目录的 `video` 文件夹**中（不存在时自动创建）：

- 视频：`RSC_YYYY-MM-DD_HH-MM-SS.mp4`
- 截图：`SHOT_YYYY-MM-DD_HH-MM-SS.png`

程序设置保存在注册表：

```text
HKEY_CURRENT_USER\Software\RSC
```

特别说明文本每次启动时都会清空，不会跨会话保留。

## 系统要求

- Windows 10 / 11 x64（本项目仅在 Windows 上构建和运行）
- 录制 MP4 使用 Windows Media Foundation，音频采集使用 WASAPI
- 无需安装额外的运行库；使用下方的静态链接方式构建后，只需要一个 `rsc.exe`

## 从源码构建

需要 Rust 1.74 或更高版本。本项目使用 `x86_64-pc-windows-gnu` 工具链和 MinGW-w64 完成构建：

```powershell
# 安装 GNU 工具链（已安装可跳过）
rustup toolchain install stable-x86_64-pc-windows-gnu

# 确保 MinGW-w64 的 gcc 在 PATH 中，例如：
# $env:Path = "$env:TEMP\mingw\mingw64\bin;$env:Path"

# 静态链接 libgcc 等运行库，生成单文件可执行程序
$env:RUSTFLAGS = "-C link-args=-static"

cargo +stable-x86_64-pc-windows-gnu build --release
```

构建完成后，可执行文件位于：

```text
target\release\rsc.exe
```

也可以使用 MSVC 工具链构建（需要安装 Visual Studio C++ Build Tools 和 Windows SDK），但本仓库的发布版本使用上面的 GNU 静态链接方式生成。

## 项目结构

```text
src/
├─ main.rs        程序入口：DPI 感知、GDI+ 初始化
├─ app.rs         应用状态机、录制会话与动作调度
├─ config.rs      设置模型与序列化
├─ keys.rs        按键徽章使用的按键表
├─ strutil.rs     中英文本地化文本
├─ media/         屏幕采集、Media Foundation 编码、WASAPI 音频、摄像头、GIF
├─ platform/      Win32 封装：GDI/GDI+、窗口、托盘、注册表等
└─ ui/            自绘界面：取景框、工具栏、摄像头、特别说明、导出、改键等
assets/           图标、位图、SVG 与 Windows 资源脚本
tools/            图标生成辅助脚本（Python，可选）
build.rs          编译时嵌入图标资源
Cargo.toml
Cargo.lock
```

## 技术栈

- Rust 2021
- [`windows`](https://crates.io/crates/windows) crate（Win32 API 绑定）
- Win32 GDI / GDI+ 自绘界面
- Windows Media Foundation 编码与 MP4 输出
- WASAPI 音频采集

## 许可

MIT License（见 `Cargo.toml` 中的 `license` 字段）。

---

开发者：yintuo
