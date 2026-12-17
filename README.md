<div align="center">

# Mod Studio (`mod-previewer`)

**高性能通用 Mod 预览器、无损编辑器与 MCP 服务端（纯 Rust 原生构建）**

[![Rust](https://img.shields.io/badge/Rust-2021%20Edition-orange?logo=rust)](https://www.rust-lang.org/)
[![Version](https://img.shields.io/badge/Version-0.3.0-blue)](#快速开始)
[![OpenGL](https://img.shields.io/badge/Renderer-OpenGL%203.3%20%2B%20CPU-5586A4?logo=opengl)](#核心特性)
[![MCP](https://img.shields.io/badge/MCP-JSON--RPC%202.0-10B981)](#mcp-model-context-protocol-集成)
[![Platform](https://img.shields.io/badge/Platform-Windows%20%7C%20Linux-6366F1)](#环境要求)

<p>
  <a href="#核心特性">核心特性</a> •
  <a href="#支持格式">支持格式</a> •
  <a href="#快速开始">快速开始</a> •
  <a href="#使用指南">使用指南</a> •
  <a href="#mcp-model-context-protocol-集成">MCP 集成</a> •
  <a href="#项目架构">项目架构</a> •
  <a href="#开发与测试">开发与测试</a>
</p>

</div>

---

## 简介

**Mod Studio** 是一款基于 **Rust + egui/eframe + OpenGL 3.3 (`glow`) + `mocari` + `texture2ddecoder`** 构建的通用游戏 Mod 预览、可视化编辑与 **MCP (Model Context Protocol)** 工具链。

软件不针对任何特定游戏或 Unity 版本做硬编码，依靠通用 **TypeTree 动态反序列化/重序列化** 与纯 Rust Live2D 运行时，支持打开任意 **UnityFS AssetBundle**、裸 `.assets`、独立 **Live2D 目录**、**3D Mesh** 以及图片资源，提供实时预览、局部 UV 贴图编辑、图集零重叠自动重排、部件与网格增删改、重打包保存为新 Mod，以及面向 AI 助手的无头 MCP 服务。

> [!NOTE]
> Windows 桌面端 `mod-previewer.exe` 编译为原生 GUI 子系统（`#![windows_subsystem = "windows"]`），启动时**无命令行黑框**；命令行工具与 MCP stdio 服务端由独立的 `mod-previewer-mcp.exe` 提供。

---

## 核心特性

### 1. 实时预览与多模态检查
- **Live2D 纯 Rust 渲染**：无需外部闭源 DLL，支持多层/反向裁剪蒙版（含 >36 蒙版动态回退）、Normal / Additive / Multiply 混合、正片叠底与滤色着色、动作时间轴与倍速控制、Physics3 物理模拟、视线跟随、线框叠加与透明背景 PNG 截图。
- **真·部件与网格独显**：按 Drawable 粒度精准隔离渲染，独显子部件时不会误显父级容器挂载的其他网格，同时保持裁剪蒙版完整生效。
- **全格式 Unity Texture2D 解码**：内置 ASTC (`4x4`–`12x12` RGB/RGBA/HDR)、BC1–BC7 (DXT1/DXT5)、ETC1/ETC2/EAC、PVRTC、ATC、Crunch / UnityCrunch 与未压缩 RGBA/Half/Float 解码，支持 RGBA 分通道检视。
- **Unity 3D Mesh 预览**：通用解析 `m_VertexData` / `m_IndexBuffer`，提供轨道相机、贴图映射、线框模式与 Wavefront `.obj` 导出。
- **通用资源浏览器与场景树**：虚拟滚动浏览数千至数万 Unity 对象，支持按类筛选、GameObject Transform 层级树浏览、TypeTree JSON 检查与编辑、TextAsset 在线编辑与原始二进制导出。

### 2. 贴图局部编辑、零重叠重排与部件双向联动
- **UV 区域自动高亮与联动**：在「贴图」页自动叠加模型**实际用到的 UV 区域**（可按 Live2D 部件、单个 ArtMesh 或 3D Mesh 分组）。点击画布任意区域自动关联对应部件并显示层级路径，支持一键定位或独显预览；在 Live2D 画面中点选角色也可反向聚焦到对应图集区域。
- **局部 UV 遮罩编辑栈**：仅对选中区域执行调色（亮度/对比度/饱和度/色相/透明度）、着色（Tint）、透明擦除、边缘扩张/羽化、`导出区域 PNG` 与`替换区域`，多区域图层栈互不覆盖。
- **图集插入零重叠自动重排**：支持向现有图集直接插入新图片（**不要求立即绑定网格或部件**），通过 Union-Find UV 岛聚类 + **MaxRects-BSSF** 自动重排并强制执行两两零重叠校验，同时自动仿射重映射全部模型 UV；删除未绑定图块、网格或部件时同样自动清理并紧凑重排，另支持独立新增/删除贴图页。

### 3. 部件 / 网格 / 模型增删改与彻底还原
- **通用 `.moc3` 二进制编辑**：支持大小端感知与 64 字节对齐重定位，可直接在 GUI 中**新建 / 编辑（ID、显示名、父级）/ 删除部件**与**新建 / 编辑（ID、部件、贴图页、UV 重绑、混合模式、不透明度、绘制序、位移缩放）/ 删除网格**，即时热重载预览。
- **隐藏状态永久持久化**：在「部件」页隐藏或调节部件透明度后，保存新 Mod 时自动同时烘焙写入 `.moc3`（关键帧透明度与可见性）与 Unity `CubismPart`（无需先手动点「写入」），重新打开或播放游戏动作时隐藏状态永久生效。
- **彻底还原机制**：首次修改自动快照原始贴图、`.moc3`、部件显示名与 2D/3D 网格 UV，还原时同步恢复像素与全部网格 UV/结构，避免贴图与网格错位。
- **同名目录导出与重打包**：导出标准 Live2D 目录或另存独立 Live2D 时自动嵌套至 `<目标目录>/<模型同名文件夹>/`；UnityFS 支持选择 **LZ4（游戏兼容）** 或 **无压缩** 重打包保存为全新 Mod 文件。

### 4. 内置 MCP 服务端
- 完整实现 MCP JSON-RPC 2.0（自动兼容换行分隔 JSON 与 `Content-Length` 两种 stdio 帧格式），日志严格输出至 `stderr`，确保 `stdout` 协议纯净。
- 内置会话缓存与**纯 CPU 无头 Live2D 渲染器**，支持 AI 助手检查 Mod、解码贴图、无头渲染任意动作/姿态/独显视图，以及执行贴图/区域/图集重排/部件/网格/TypeTree JSON 补丁重打包。

---

## 支持格式

| 资源类型 | 读取与预览 | 编辑与导出能力 |
| :--- | :--- | :--- |
| **UnityFS AssetBundle** (`.unity3d` / 无后缀包) | 完整解析（LZ4 / LZMA / 无压缩）、Live2D / 3D Mesh / Texture2D / TextAsset / 层级树 / 任意对象 TypeTree JSON | 整图与局部 UV 区域编辑、图集插入重排、部件/网格/参数/`.moc3` 编辑、TextAsset 与 TypeTree JSON 补丁、**重打包为新 UnityFS (LZ4 / 无压缩)**、导出标准 Live2D 同名目录、导出 `.obj` / `.png` |
| **Unity 裸 `.assets` 文件** | 完整 TypeTree 反序列化、贴图/网格/文本浏览 | 对象补丁与贴图替换、另存新 `.assets` |
| **独立 Live2D 目录** (`.model3.json` / `.moc3`) | 实时 OpenGL 渲染、动作/表情/物理/参数/部件/网格检查 | 贴图与局部 UV 编辑、图集重排、部件与网格增删改、另存为同名 Live2D 目录 |
| **常见图片** (`.png` / `.jpg` / `.webp` / `.bmp`) | 缩放/平移、棋盘格、RGBA 分通道检视 | 调色、翻转、另存为新图片 |

---

## 快速开始

### 环境要求

- **Rust 工具链**：推荐 `1.85+`（Edition 2021）
- **Windows 编译依赖**：Visual Studio 2022 C++ Build Tools（含 Windows SDK）
- **图形环境**：支持 OpenGL 3.3+ 的显卡驱动（无头 MCP/CLI 模式无需 OpenGL）

### 从源码编译

```powershell
git clone <your-repo-url>
cd mod-previewer
cargo build --release
```

编译完成后会在 `target/release/` 生成两个可执行文件：

| 可执行文件 | 子系统 | 用途 |
| :--- | :--- | :--- |
| `mod-previewer.exe` | Windows GUI（无黑框） | 桌面端交互预览与编辑工作室 |
| `mod-previewer-mcp.exe` | Console (`stdio`) | MCP 协议服务端与命令行批处理工具 |

### 安装到全局路径（可选）

```powershell
cargo install --path .
```

安装后可在任意终端直接调用 `mod-previewer` 与 `mod-previewer-mcp`。

---

## 使用指南

### 桌面端 GUI

```powershell
# 直接启动（拖放任意 Mod 文件或文件夹进窗口即可打开）
.\target\release\mod-previewer.exe

# 启动并直接预加载指定 Mod 文件或目录
.\target\release\mod-previewer.exe C:\path\to\your_mod
```

**常用交互说明：**
- **视图操作**：左键拖拽平移、滚轮缩放、双击画面适应视图；Live2D 页开启「点选」或 `Alt + 单击` 可直接拾取画面中的部件并联动至贴图区域。
- **紧凑图标栏**：部件/网格卡片与贴图工具栏均采用矢量图标按钮（眼睛=独显、图片=定位贴图、铅笔=编辑、垃圾桶=删除、网格=重排图集、回弯箭头=彻底还原），鼠标悬停可查看完整中文提示。
- **保存为新 Mod**：点击右上角「保存新 Mod」查看改动清单，选择压缩方式并输出新文件；点击「导出 Live2D」会自动导出至所选目录下的 `<模型同名文件夹>/`。

### 命令行工具（`mod-previewer-mcp`）

```powershell
# 查看命令行帮助
.\target\release\mod-previewer-mcp.exe --help

# 检查任意 Mod 文件或目录的结构摘要
.\target\release\mod-previewer-mcp.exe --inspect C:\path\to\your_mod

# 导出为标准 Live2D 同名目录（自动写入 <out_dir>\<model_name>\）
.\target\release\mod-previewer-mcp.exe --export-live2d C:\path\to\your_mod C:\path\to\out_dir

# 无头渲染 Live2D 预览图（可选指定动作名与时间点秒数）
.\target\release\mod-previewer-mcp.exe --render C:\path\to\your_mod preview.png idle 2.5
```

---

## MCP (Model Context Protocol) 集成

`mod-previewer-mcp.exe` 不带参数启动即进入 MCP `stdio` 服务模式（也可显式传入 `--mcp`）。将下列配置中的路径替换为实际编译后的可执行文件绝对路径（若已执行 `cargo install --path .`，可将 `"command"` 简化为 `"mod-previewer-mcp"`）。

### 客户端配置

<details open>
<summary><b>Antigravity / Cursor / Windsurf / Claude Desktop（通用 <code>mcpServers</code>）</b></summary>

配置文件路径参考：
- **Antigravity**：`%USERPROFILE%\.gemini\antigravity\mcp_config.json`
- **Claude Desktop**：`%APPDATA%\Claude\claude_desktop_config.json`
- **Cursor**：`%USERPROFILE%\.cursor\mcp.json`（或项目内 `.cursor/mcp.json`）
- **Windsurf**：`%USERPROFILE%\.codeium\windsurf\mcp_config.json`

```json
{
  "mcpServers": {
    "mod-previewer": {
      "command": "C:\\path\\to\\mod-previewer\\target\\release\\mod-previewer-mcp.exe",
      "args": []
    }
  }
}
```
</details>

<details>
<summary><b>VS Code（<code>.vscode/mcp.json</code>）</b></summary>

```json
{
  "servers": {
    "mod-previewer": {
      "type": "stdio",
      "command": "C:\\path\\to\\mod-previewer\\target\\release\\mod-previewer-mcp.exe",
      "args": []
    }
  }
}
```
</details>

<details>
<summary><b>Claude Code CLI</b></summary>

```powershell
claude mcp add mod-previewer -- C:\path\to\mod-previewer\target\release\mod-previewer-mcp.exe
```
</details>

### MCP 工具一览（12 个工具）

| 工具名称 | 功能说明 | 主要参数 |
| :--- | :--- | :--- |
| `inspect_mod` | 检查任意 Mod 文件/目录，返回类型、UnityFS 信息、资源统计、贴图、3D Mesh、Live2D 参数/动作/物理摘要 | `path` |
| `list_mod_assets` | 分页列出并搜索 UnityFS / `.assets` 内对象（支持按 Unity Class 筛选） | `path`, `class_filter?`, `search?`, `offset?`, `limit?` |
| `get_asset_json` | 按 `PathID` 通过通用 TypeTree 反序列化任意 Unity 对象为 JSON | `path`, `path_id` |
| `get_mod_hierarchy` | 获取 Unity `GameObject` Transform 场景层级树 | `path`, `search?`, `max_depth?` |
| `list_live2d_details` | 列出 Live2D 参数（含显示名与范围）、部件、动作、表情与 Physics3 物理链 | `path`, `search?`, `include_parameters?`, `include_parts?`, `include_motions?`, `include_physics?` |
| `list_texture_regions` | 列出贴图上模型实际用到的 UV 区域并自动关联部件/网格（含像素包围盒与层级路径） | `path`, `texture_index?`, `grouping?` (`"part"`/`"mesh"`), `search?` |
| `export_texture_png` | 解码任意 `Texture2D` 为 PNG，支持保存文件和/或直接返回内联图像 | `path`, `texture_index?`, `texture_name?`, `output_path?`, `return_image?`, `max_preview_size?` |
| `render_live2d_preview` | **无头渲染 Live2D 预览图**，支持指定动作、时间点、参数覆盖、部件透明度、**真独显指定部件/网格**与透明背景 | `path`, `motion_name?`, `motion_time?`, `parameters?`, `part_opacities?`, `solo_part?`, `solo_drawable?`, `width?`, `height?`, `transparent?`, `output_path?`, `return_image?` |
| `export_live2d_folder` | 一键导出标准 Live2D 目录到 `<output_dir>/<model_name>/` | `path`, `output_dir` |
| `export_mesh_obj` | 将 UnityFS 中的 3D `Mesh` 导出为 Wavefront `.obj` | `path`, `output_path`, `mesh_index?`, `mesh_name?` |
| `patch_unity_mod` | **通用编辑并重打包 UnityFS / `.assets` Mod**（整图或 `region_edits` 局部 UV 编辑、图集插入零重叠重排 `atlas_operations`、部件/网格增删改 `live2d_part_edits`/`live2d_mesh_edits`、隐藏部件烘焙、`TextAsset`、`.moc3`、TypeTree JSON 补丁） | `path`, `output_path`, `compression?`, `replace_textures?`, `atlas_operations?`, `live2d_part_edits?`, `live2d_mesh_edits?`, `replace_text_assets?`, `replace_moc3_path?`, `cubism_parameters?`, `cubism_parts?`, `patch_assets?` |
| `launch_gui_preview` | 后台拉起无黑框桌面 GUI（`mod-previewer.exe`）并自动加载指定 Mod | `path?` |

### 协议冒烟验证

可在 PowerShell 中通过标准输入快速验证 MCP 握手与工具注册：

```powershell
@(
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"smoke","version":"1.0"}}}'
  '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}'
) | .\target\release\mod-previewer-mcp.exe
```

---

## 项目架构

```text
mod-previewer/
├── Cargo.toml                  # 依赖配置与双二进制目标定义
├── src/
│   ├── main.rs                 # GUI 入口（Windows GUI 子系统，支持 --mcp 回退）
│   ├── lib.rs                  # 核心库模块导出
│   ├── bin/
│   │   └── mod-previewer-mcp.rs# MCP stdio 服务端 & CLI 入口
│   ├── app.rs                  # egui 深色工作室 UI、自绘矢量图标与交互工作流
│   ├── mod_loader.rs           # 通用 Mod 自动探测与统一加载层
│   ├── editor.rs               # 无损编辑会话、UV 区域遮罩图层栈与彻底还原管理
│   ├── atlas.rs                # UV 岛聚类、MaxRects-BSSF 零重叠图集重排器
│   ├── mcp.rs                  # MCP JSON-RPC 2.0 协议路由与 12 个工具实现
│   ├── live2d/
│   │   ├── mod.rs              # Live2D 场景运行时、动作/物理/真独显与同名目录导出
│   │   └── moc3_edit.rs        # 通用 .moc3 二进制编辑器（部件/网格/UV/透明度烘焙）
│   ├── renderer/
│   │   ├── live2d_gl.rs        # OpenGL 3.3 Live2D 渲染器（多蒙版 FBO / 混合模式）
│   │   ├── live2d_cpu.rs       # 纯 CPU 无头 Live2D 光栅渲染器
│   │   └── mesh_gl.rs          # OpenGL 3.3 3D Mesh 轨道预览渲染器
│   └── unity/
│       ├── bundle.rs           # UnityFS AssetBundle 容器解包（LZ4 / LZMA）
│       ├── serialized.rs       # 通用 SerializedFile TypeTree 动态读/写引擎
│       ├── texture.rs          # 全格式 Texture2D 解码器
│       ├── mesh.rs             # Unity 3D Mesh 顶点/索引解析与 OBJ 导出
│       ├── anim.rs             # Unity AnimationClip 轨道解码与 motion3 转换
│       ├── writer.rs           # UnityFS / .assets 重打包与对象补丁写入器
│       └── mod.rs              # Unity 包聚合解析（层级树 / Cubism 资源提取）
└── README.md
```

---

## 开发与测试

```powershell
# 静态检查
cargo check --all-targets

# 运行单元测试（包含图集重排与贴图/网格/.moc3 彻底还原回归测试）
cargo test --release --lib

# 构建发布版本
cargo build --release
```

---

## 致谢

本项目依托以下优秀的 Rust 开源生态构建：

- [`egui` / `eframe`](https://github.com/emilk/egui) — 即时模式跨平台 GUI 框架
- [`glow`](https://github.com/grovesNL/glow) — 轻量级 OpenGL 绑定
- [`mocari`](https://crates.io/crates/mocari) — 纯 Rust Live2D Cubism `.moc3` 解析与运行时
- [`texture2ddecoder`](https://crates.io/crates/texture2ddecoder) — 压缩纹理格式解码库
- [`lz4_flex`](https://crates.io/crates/lz4_flex) & [`lzma-rs`](https://crates.io/crates/lzma-rs) — UnityFS 压缩块编解码
