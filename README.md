<div align="center">

# Mod Studio (`mod-previewer`)

**高性能通用 Mod 预览器、无损编辑器与 MCP 服务端**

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
> GUI 预览编辑器、后台系统托盘 MCP 服务端（HTTP + Stdio 桥接）与命令行工具已全部统一合并到单一可执行文件 `mod-previewer.exe` 中，无持久化配置，内置单实例防重复启动。

---

## 核心特性

### 1. 实时预览与多模态检查
- **Live2D 纯 Rust 渲染**：无需外部闭源 DLL，支持多层/反向裁剪蒙版（含 >36 蒙版动态回退）、Normal / Additive / Multiply 混合、正片叠底与滤色着色、动作时间轴与倍速控制、Physics3 物理模拟、视线跟随、线框叠加与透明背景 PNG 截图。
- **部件与网格独显**：按 Drawable 粒度精准隔离渲染，独显子部件时不会误显父级容器挂载的其他网格，同时保持裁剪蒙版完整生效。
- **全格式 Unity Texture2D 解码**：内置 ASTC (`4x4`–`12x12` RGB/RGBA/HDR)、BC1–BC7 (DXT1/DXT5)、ETC1/ETC2/EAC、PVRTC、ATC、Crunch / UnityCrunch 与未压缩 RGBA/Half/Float 解码，支持 RGBA 分通道检视。
- **Unity 3D Mesh 预览**：通用解析 `m_VertexData` / `m_IndexBuffer`，提供轨道相机、贴图映射、线框模式与 Wavefront `.obj` 导出。
- **通用资源浏览器与场景树**：虚拟滚动浏览数千至数万 Unity 对象，支持按类筛选、GameObject Transform 层级树浏览、TypeTree JSON 检查与编辑、TextAsset 在线编辑与原始二进制导出。

### 2. 贴图局部编辑、零重叠重排与部件双向联动
- **UV 区域自动高亮与联动**：在「贴图」页自动叠加模型**实际用到的 UV 区域**（可按 Live2D 部件、单个 ArtMesh 或 3D Mesh 分组）。点击画布任意区域自动关联对应部件并显示层级路径，支持一键定位或独显预览；在 Live2D 画面中点选角色也可反向聚焦到对应图集区域。
- **局部 UV 遮罩编辑栈**：仅对选中区域执行调色（亮度/对比度/饱和度/色相/透明度）、着色（Tint）、透明擦除、边缘扩张/羽化、`导出区域 PNG` 与`替换区域`，多区域图层栈互不覆盖。
- **图集插入零重叠自动重排**：支持向现有图集直接插入新图片，通过 Union-Find UV 岛聚类 + **MaxRects-BSSF** 自动重排并仿射重映射全部模型 UV。

### 3. 部件 / 网格 / 模型增删改与还原
- **通用 `.moc3` 二进制编辑**：支持大小端感知与 64 字节对齐重定位，可直接在 GUI 中**新建 / 编辑（ID、显示名、父级）/ 删除部件**与**新建 / 编辑（ID、部件、贴图页、UV 重绑、混合模式、不透明度、绘制序、位移缩放）/ 删除网格**，即时热重载预览。
- **隐藏状态永久持久化**：在「部件」页隐藏或调节部件透明度后，保存新 Mod 时自动同时烘焙写入 `.moc3`（关键帧透明度与可见性）与 Unity `CubismPart`（无需先手动点「写入」），重新打开或播放游戏动作时隐藏状态永久生效。
- **还原机制**：首次修改自动快照原始贴图、`.moc3`、部件显示名与 2D/3D 网格 UV，还原时同步恢复像素与全部网格 UV/结构，避免贴图与网格错位。

### 4. 内置 MCP 服务端
- 完整实现 MCP JSON-RPC 2.0（自动兼容换行分隔 JSON 与 `Content-Length` 两种 stdio 帧格式），**日志输出至 `stderr`**。
- 内置 mtime/size 校验 LRU 缓存、**内存态交互编辑会话（`edit_session_*`）**、**纯 CPU 无头 Live2D & 3D Mesh 渲染器**、双向像素/UV 拾取与 Mod 差异对比，提供 **32 个 MCP 工具**，让 AI Agent 无需翻阅或手写源码脚本即可完成全流程 Mod 分析、预览、编辑与重打包。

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
- **图形环境**：支持 DirectX 12 / Vulkan（默认 `wgpu`）或 OpenGL 3.3+（`--renderer glow` 回退）；后台无头 MCP/CLI 模式无需显卡窗口

### 从源码编译

```powershell
git clone <your-repo-url>
cd mod-previewer
cargo build --release
```

编译完成后在 `target/release/` 生成单一统一可执行文件 `mod-previewer.exe`：
- **单实例防重复启动**：重复启动不会产生多实例；再次双击或带 `--gui` 会唤醒已有窗口。
- **非命令行（如双击）启动**：直接进入 GUI，**MCP 默认不开启**；可在顶栏右上角点击「`○ MCP 未开启`」手动配置端口并开启/停止。
- **命令行启动**：默认**不启动 GUI**，直接后台启动 MCP 服务（默认端口 `17865`，可用 `--port` / `-p` 指定端口）；传入 `--gui` 时同时打开界面。
- **关闭窗口保持后台 MCP**：当 MCP 已开启时，关闭 GUI 窗口自动最小化至 Windows 系统托盘继续提供服务；MCP 未开启时关闭窗口直接退出。

### 安装到全局路径（可选）

```powershell
cargo install --path .
```

安装后可在任意终端直接调用 `mod-previewer`。

---

## 使用指南

### 桌面端 GUI 与后台模式

**常用交互说明：**
- **视图操作**：左键拖拽平移、滚轮缩放、双击画面适应视图；Live2D 页开启「点选」或 `Alt + 单击` 可直接拾取画面中的部件并联动至贴图区域。
- **图标栏**：眼睛=独显、图片=定位贴图、铅笔=编辑、垃圾桶=删除、网格=重排图集、回弯箭头=**还原为初始状态**。
- **保存为新 Mod**：点击右上角「保存新 Mod」查看改动清单，选择压缩方式并输出新文件；点击「导出 Live2D」会自动导出至所选目录下的 `<模型同名文件夹>/`。
- **MCP 服务控制**：点击右上角「`○ MCP 未开启` / `● MCP :17865`」按钮或在系统托盘图标右键，可随时开启/停止本地 MCP 服务、修改监听端口、一键复制客户端配置或完全退出程序。

### 命令行工具（`mod-previewer`）

```powershell
# 查看命令行帮助
.\target\release\mod-previewer.exe --help

# 命令行启动（默认不开启 GUI，仅后台启动 MCP，默认端口 17865）
.\target\release\mod-previewer.exe

# 命令行指定端口后台启动 MCP（不开启 GUI）
.\target\release\mod-previewer.exe --port 18080

# 命令行同时启动 GUI 与 MCP（可选附带端口与初始文件）
.\target\release\mod-previewer.exe --gui --port 18080

# 查看运行中实例状态 / 彻底停止后台实例
.\target\release\mod-previewer.exe --status
.\target\release\mod-previewer.exe --quit

# 检查任意 Mod 文件或目录的结构摘要
.\target\release\mod-previewer.exe --inspect C:\path\to\your_mod

# 导出为标准 Live2D 同名目录（自动写入 <out_dir>\<model_name>\）
.\target\release\mod-previewer.exe --export-live2d C:\path\to\your_mod C:\path\to\out_dir

# 无头渲染 Live2D 预览图（可选指定动作名与时间点秒数）
.\target\release\mod-previewer.exe --render C:\path\to\your_mod preview.png idle 2.5
```

---

## MCP (Model Context Protocol) 

`mod-previewer.exe` 同时支持两种接入方式：
1. **本地 Streamable HTTP（推荐，随主程序后台常驻）**：主程序在 GUI 运行或关闭窗口最小化到托盘后，持续监听 `http://127.0.0.1:17865/mcp`（端口可在设置中修改）。
2. **Stdio 模式（`mod-previewer.exe --mcp`）**：若主程序已在后台运行，`--mcp` 会自动透明桥接到主实例（共享缓存、内存编辑会话与 GUI 唤醒）；若主程序未启动则自动独立提供 stdio MCP 服务。

### 客户端配置

<details open>
<summary><b>Antigravity / Cursor / Windsurf / Claude Desktop（通用 <code>mcpServers</code>）</b></summary>

配置文件路径参考：
- **Antigravity**：`%USERPROFILE%\.gemini\antigravity\mcp_config.json`
- **Claude Desktop**：`%APPDATA%\Claude\claude_desktop_config.json`
- **Cursor**：`%USERPROFILE%\.cursor\mcp.json`（或项目内 `.cursor/mcp.json`）
- **Windsurf**：`%USERPROFILE%\.codeium\windsurf\mcp_config.json`

**Stdio 方式（推荐兼容所有客户端，自动桥接后台主实例）：**
```json
{
  "mcpServers": {
    "mod-previewer": {
      "command": "C:\\path\\to\\mod-previewer\\target\\release\\mod-previewer.exe",
      "args": ["--mcp"]
    }
  }
}
```

**Streamable HTTP 方式（直连后台常驻主实例）：**
```json
{
  "mcpServers": {
    "mod-previewer": {
      "url": "http://127.0.0.1:17865/mcp"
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
      "command": "C:\\path\\to\\mod-previewer\\target\\release\\mod-previewer.exe",
      "args": ["--mcp"]
    }
  }
}
```
</details>

<details>
<summary><b>Claude Code CLI</b></summary>

```powershell
claude mcp add mod-previewer -- C:\path\to\mod-previewer\target\release\mod-previewer.exe --mcp
```
</details>

### MCP 工具一览（32 个工具）

> 所有查询、渲染、拾取与导出工具均同时支持 `path`（磁盘文件/目录）或 `session_id`（`edit_session_open` 打开的内存态未保存编辑会话，亦可传 `path: "session:<id>"`）。

#### 1. 资产与结构深度检查
| 工具名称 | 功能说明 | 主要参数 |
| :--- | :--- | :--- |
| `inspect_mod` | 检查任意 Mod 文件/目录/会话，返回类型、UnityFS 节点与资源流、类分布、贴图、3D Mesh、TextAsset（含 PathID）、Live2D 完整摘要 | `path?`, `session_id?` |
| `list_bundle_nodes` | 列出 UnityFS 全部分段节点（`SerializedFile` 版本/对象数、`.resS`/`.resource` 流大小）及可搜索分页的 `container_paths` | `path?`, `session_id?`, `search_container?`, `container_offset?`, `container_limit?` |
| `list_mod_assets` | 分页列出并搜索 UnityFS / `.assets` 对象（支持 `class_filter`、`script_filter`、`sf_index` 与排序） | `path?`, `session_id?`, `sf_index?`, `class_filter?`, `script_filter?`, `search?`, `sort_by?`, `offset?`, `limit?` |
| `get_asset_json` | 按 `PathID` 通用反序列化任意 Unity 对象为 JSON，支持无截断读取（`max_array_items=0` / `max_string_length=0`）、`field_path` 深层字段定位与 `include_typetree` 结构导出 | `path?`, `session_id?`, `path_id`, `sf_index?`, `field_path?`, `max_array_items?`, `max_string_length?`, `include_typetree?` |
| `get_asset_references` | 追踪 Unity `PPtr` 引用关系，返回指定对象的全部出向引用（outgoing）与全包入向引用（incoming） | `path?`, `session_id?`, `path_id`, `sf_index?`, `include_outgoing?`, `include_incoming?`, `max_incoming?` |
| `read_text_asset` | 完整无截断读取（或按行分页读取/导出）任意 Unity `TextAsset`（`physics3.json`、脚本、配置等）或独立 Live2D 物理文件 | `path?`, `session_id?`, `path_id?`, `name?`, `index?`, `start_line?`, `line_count?`, `max_chars?`, `output_path?` |
| `get_mod_hierarchy` | 获取 Unity `GameObject` Transform 场景层级树，支持附加组件与脚本列表（`include_components`） | `path?`, `session_id?`, `search?`, `max_depth?`, `include_components?` |
| `diff_mods` | 对比任意两个 Mod（或磁盘原版与未保存会话）的贴图像素差异、Live2D 部件/网格/参数改动、Unity 对象增删改与 TextAsset 差异 | `path_a?`, `session_id_a?`, `path_b?`, `session_id_b?`, `compare_pixels?` |

#### 2. Live2D 拓扑、动作分析与空间拾取
| 工具名称 | 功能说明 | 主要参数 |
| :--- | :--- | :--- |
| `list_live2d_details` | 列出 Live2D 参数（范围/默认值/显示名）、部件父子层级与隐藏/删除状态、动作、表情参数增量与 Physics3 物理链输入输出绑定 | `path?`, `session_id?`, `search?`, `include_parameters?`, `include_parts?`, `include_drawable_ids?`, `include_motions?`, `include_physics?`, `include_physics_json?` |
| `list_live2d_drawables` | 分页/筛选/排序列出全部 ArtMesh 网格（父部件、父变形器、贴图槽、绘制序、不透明度、混合模式、双面/反蒙版/可见标志、裁剪蒙版、顶点数、世界与 UV/像素包围盒） | `path?`, `session_id?`, `part_id?`, `include_descendants?`, `texture_index?`, `search?`, `only_visible?`, `only_masked?`, `sort_by?`, `offset?`, `limit?` |
| `get_live2d_drawable_details` | 深度检视单个 ArtMesh 的变形器祖先链、关键帧不透明度/绘制序、蒙版，以及默认或任意动作姿态下的顶点/UV/三角索引 | `path?`, `session_id?`, `drawable_id?`, `drawable_index?`, `include_vertices?`, `include_uvs?`, `include_indices?`, `motion_name?`, `motion_time?`, `parameters?` |
| `inspect_live2d_moc3_structure` | 检查 `.moc3` 二进制头、字节序、各段计数与完整 Deformer（Warp/Rotation）层级树 | `path?`, `session_id?`, `search_deformers?`, `include_deformers?` |
| `inspect_live2d_motion` | 解析任意 Live2D 动作或 Unity `AnimationClip` 轨道与曲线极值，支持指定时间点采样并导出 `.motion3.json` | `path?`, `session_id?`, `motion_name?`, `path_id?`, `search_tracks?`, `include_other_tracks?`, `sample_count?`, `sample_times?`, `export_motion3_path?`, `return_motion3_json?` |
| `list_texture_regions` | 列出贴图上模型实际用到的 UV 区域并自动关联部件/网格（含像素包围盒、层级路径与会话中的未绑定图集块） | `path?`, `session_id?`, `texture_index?`, `grouping?`, `search?` |
| `pick_live2d_point` | 在 Live2D 渲染画布像素/归一化/世界坐标处执行前向到后向 Alpha 精确拾取，返回命中的 ArtMesh 栈、所属部件、UV 与贴图像素 | `path?`, `session_id?`, `pixel?`, `normalized?`, `world?`, `width?`, `height?`, `camera_zoom?`, `camera_pan?`, `motion_name?`, `motion_time?`, `alpha_threshold?` |
| `hit_test_texture_uv` | 在贴图图集像素或 UV 坐标处命中测试，返回覆盖该点的全部部件/网格区域及精确 RGBA 像素值 | `path?`, `session_id?`, `texture_index?`, `texture_name?`, `pixel?`, `uv?`, `grouping?` |

#### 3. 无头渲染与资源导出
| 工具名称 | 功能说明 | 主要参数 |
| :--- | :--- | :--- |
| `export_texture_png` | 解码任意 `Texture2D` 为 PNG，支持 RGBA 分通道检视（`channel`）、局部裁剪（`crop_rect`）与 UV 网格/部件高亮叠加（`overlay_uv`） | `path?`, `session_id?`, `texture_index?`, `texture_name?`, `path_id?`, `channel?`, `crop_rect?`, `overlay_uv?`, `highlight_part_id?`, `highlight_drawable_id?`, `output_path?`, `return_image?` |
| `export_texture_region_png` | 按精确 UV 遮罩裁剪并导出单个 Live2D 部件、ArtMesh 或 3D Mesh 贴图区域 PNG | `path?`, `session_id?`, `part_id?`, `drawable_id?`, `region_id?`, `texture_index?`, `pad_px?`, `mask_outside?`, `output_path?`, `return_image?` |
| `render_live2d_preview` | **无头渲染 Live2D 预览图**，支持动作、表情、视线跟随、Physics3 物理预热、参数/部件覆盖、隐藏列表、多目标独显与自动特写构图（`auto_frame_solo`）、缩放平移与线框叠加 | `path?`, `session_id?`, `motion_name?`, `motion_time?`, `expression_name?`, `look_at?`, `simulate_physics_seconds?`, `parameters?`, `part_opacities?`, `hide_parts?`, `hide_drawables?`, `solo_part?`, `solo_parts?`, `solo_drawable?`, `auto_frame_solo?`, `camera_zoom?`, `camera_pan?`, `world_rect?`, `wireframe?`, `transparent?`, `output_path?`, `return_image?` |
| `render_mesh_preview` | **纯 CPU 无头 3D Mesh 预览渲染器**，支持轨道相机角度/距离、贴图映射、光照与线框叠加 | `path?`, `session_id?`, `mesh_index?`, `mesh_name?`, `texture_index?`, `yaw_deg?`, `pitch_deg?`, `distance?`, `wireframe?`, `width?`, `height?`, `transparent?`, `output_path?`, `return_image?` |
| `export_live2d_folder` | 一键导出标准 Live2D 目录到 `<output_dir>/<model_name>/` | `path?`, `session_id?`, `output_dir` |
| `export_mesh_obj` | 将 Unity 3D `Mesh` 导出为 Wavefront `.obj` | `path?`, `session_id?`, `output_path`, `mesh_index?`, `mesh_name?` |
| `export_raw_asset` | 提取原始二进制数据（Unity 对象、`.moc3`、`.resS`/`.resource` 资源流、`SerializedFile` 或 `TextAsset` 原始字节，支持分片偏移） | `path?`, `session_id?`, `target`, `path_id?`, `sf_index?`, `resource_name?`, `offset?`, `length?`, `output_path?`, `return_base64?` |
| `launch_gui_preview` | 后台拉起无黑框桌面 GUI（`mod-previewer.exe`）并自动加载指定 Mod | `path?` |

#### 4. 全格式编辑、重打包与内存态交互会话
| 工具名称 | 功能说明 | 主要参数 |
| :--- | :--- | :--- |
| `patch_mod` | **通用一步式 Mod 编辑器与重打包器**（支持 UnityFS / `.assets` / 独立 Live2D 目录 / `.moc3` / 图片）：贴图替换/调色/像素贴片 `paste_images`/UV 局部 `region_edits`、图集零重叠重排 `atlas_operations`、部件/网格/变形器/蒙版/参数编辑（`live2d_part_edits` / `live2d_mesh_edits` / `live2d_parameter_edits`）、3D Mesh `.obj` 替换（`replace_meshes`）、TextAsset 文本/文件/二进制替换、TypeTree JSON 补丁（支持数组伸缩与 `$base64`/`$file`）、原始对象与资源流替换 | `path`, `output_path`, `compression?`, `replace_textures?`, `atlas_operations?`, `texture_page_operations?`, `live2d_part_edits?`, `live2d_mesh_edits?`, `live2d_parameter_edits?`, `replace_meshes?`, `replace_text_assets?`, `replace_moc3_path?`, `cubism_parameters?`, `cubism_parts?`, `patch_assets?`, `replace_raw_objects?`, `replace_resources?` |
| `patch_unity_mod` | `patch_mod` 的向后兼容别名，具备完全一致的全量编辑与重打包能力 | 同 `patch_mod` |
| `edit_session_open` | 打开内存态编辑会话，支持高频修改 + 毫秒级实时预览而无需每次重压缩打包 | `path`, `session_id?` |
| `edit_session_apply` | 向打开的会话即时应用任意编辑操作并热重载内存模型与贴图 | `session_id` + 同 `patch_mod` 编辑参数 |
| `edit_session_status` | 查看会话待保存改动清单、日志与未绑定图集块（省略 `session_id` 列出所有活跃会话） | `session_id?` |
| `edit_session_revert` | 按范围选择性撤销（`all` / `texture` / `region` / `moc3` / `text_asset` / `asset` / `loose_sprite`） | `session_id`, `scope`, `texture_index?`, `region_id?`, `sprite_id?`, `path_id?`, `name?` |
| `edit_session_save` | 将会话中的全部改动打包保存到磁盘并自动失效读缓存 | `session_id`, `output_path`, `compression?`, `close_after_save?` |
| `edit_session_close` | 关闭会话并释放内存 | `session_id` |

### 协议验证

可在 PowerShell 中通过标准输入快速验证 MCP 握手与工具注册：

```powershell
@(
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"smoke","version":"1.0"}}}'
  '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}'
) | .\target\release\mod-previewer.exe --mcp
```

---

## 项目架构

```text
mod-previewer/
├── Cargo.toml                  # 依赖配置与统一单二进制目标定义
├── src/
│   ├── main.rs                 # 统一入口（GUI / 后台托盘宿主 / MCP stdio 桥接 / CLI）
│   ├── lib.rs                  # 核心库模块导出
│   ├── host.rs                 # 单实例互斥锁、本地 HTTP MCP + IPC 服务、配置持久化与 Windows 系统托盘
│   ├── app.rs                  # egui 深色工作室 UI、设置弹窗、托盘联动与交互工作流
│   ├── mod_loader.rs           # 通用 Mod 自动探测与统一加载层
│   ├── editor.rs               # 无损编辑会话、UV 区域遮罩图层栈与彻底还原管理
│   ├── atlas.rs                # UV 岛聚类、MaxRects-BSSF 零重叠图集重排器
│   ├── mcp/
│   │   ├── mod.rs              # MCP JSON-RPC 2.0 协议路由、stdio 透明桥接与分发
│   │   ├── state.rs            # mtime 校验 LRU 缓存与内存态编辑会话管理
│   │   ├── schema.rs           # 32 个 MCP 工具的 JSON Schema 定义
│   │   ├── inspect.rs          # Unity / Live2D 深度检查、动作曲线与像素/UV 拾取
│   │   ├── render.rs           # 无头 2D/3D 渲染、UV 叠加、区域裁剪与原始导出
│   │   ├── edit.rs             # 全格式通用编辑器、重打包与会话生命周期管理
│   │   ├── diff.rs             # Mod / 会话多维差异对比
│   │   └── tests.rs            # MCP 协议与端到端回归测试
│   ├── live2d/
│   │   ├── mod.rs              # Live2D 场景运行时、动作/物理/真独显与同名目录导出
│   │   └── moc3_edit.rs        # 通用 .moc3 二进制编辑器（部件/网格/变形器/蒙版/参数/UV 烘焙）
│   ├── renderer/
│   │   ├── live2d_wgpu.rs      # 原生 wgpu (DX12/Vulkan/Metal) Live2D 渲染器
│   │   ├── mesh_wgpu.rs        # 原生 wgpu (DX12/Vulkan/Metal) 3D Mesh 离屏深度渲染器
│   │   ├── live2d_gl.rs        # OpenGL 3.3 Live2D 渲染器（--renderer glow 回退）
│   │   ├── live2d_cpu.rs       # 纯 CPU 无头 Live2D 光栅渲染器（相机/独显特写/线框）
│   │   ├── mesh_cpu.rs         # 纯 CPU 无头 3D Mesh Z-Buffer 光栅渲染器
│   │   └── mesh_gl.rs          # OpenGL 3.3 3D Mesh 轨道预览渲染器（--renderer glow 回退）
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
