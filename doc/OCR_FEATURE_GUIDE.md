# 字幕 OCR 识别与 VobSub 位图提取功能说明文档

本文档详细说明 `ocr-included` 分支在 `subtle` 中新增的两项核心字幕转换功能、涉及的代码改动清单、核心技术方案与跨平台（macOS Universal / Windows）构建说明。

> 另见：
> - 硬件解码器（`HardwareDecoder`）专项审计与修复说明：[`doc/HARDWARE_DECODER_IMPROVEMENTS.md`](./HARDWARE_DECODER_IMPROVEMENTS.md)
> - Pull Request 提交说明汇总：[`doc/PULL_REQUEST_DESCRIPTION.md`](./PULL_REQUEST_DESCRIPTION.md)

---

## 一、功能概览

在顶部工具栏 **「提取内嵌软字幕」** 按钮紧邻右侧新增 **「字幕 OCR 识别转换」** 入口（原生系统弹出菜单，点击外部或按 `Esc` 即可关闭），支持两种识别模式，识别完成后自动清洗文本与时间轴并生成标准 UTF-8 **SRT** 字幕直接导入编辑区：

1. **视频内嵌硬字幕（Burned-in Subtitles）OCR 识别**
   - **默认免手动框选（完整支持单行与双行字幕）**：在所选时间范围内自动加密抽取 16～60 个采样帧锁定字幕行锚点（自动拆分 DBNet 粘连的双行合并框、识别低频折行第二行及双语上下双行），也可一键「预探测范围」提前在画面预览，或切换为手动拖拽选区（ROI）。
   - **自定义时间轴识别范围**：支持设置起止时间戳（默认读取编辑器已设入点/出点，或一键将当前预览画面时间设为起点/终点），精准跳过片头 OP、片尾演职员表等无须识别的片段。
   - **高速批量推理与抗背景网格误检**：锚点锁定后跳过全片常规 2D 检测，直接进行单行紧致裁剪 + 批量识别；对短文本或中等置信度候选自动启用 ~1.5ms 按需 DBNet 二次验真与几何网格/横杠特征过滤，大幅抑制篮筐编网、栅栏等背景纹理误检。进度栏实时显示百分比、当前时间、已识别条数与实时倍速，支持随时取消并立即释放资源。
2. **视频内嵌 VobSub / 位图图形字幕提取与 OCR 识别**
   - 支持 MKV / MP4 / VOB / TS 等容器中的 `dvd_subtitle`（`S_VOBSUB`）、`hdmv_pgs_subtitle`（PGS）、`dvb_subtitle`、`xsub`、`dvb_teletext` 图形字幕轨。
   - **严禁解码视频流**：直接解复用位图字幕包与精确时间戳，零视频帧解码开销。
   - 若当前视频不含位图字幕轨，菜单与弹窗中对应选项自动禁用并给出清晰状态提示。
3. **零回归兼容**
   - 原有「提取内嵌软字幕」（ASS / SRT / WebVTT 等文本轨）与所有编辑功能完全保持不变，且顺带修复了原有 `demux.rs` 中未打开解码器导致所有轨道 `codecId` 恒为空的缺陷，使音轨/字幕轨菜单能正常显示真实编码名。

---

## 二、文件改动清单

### 1. Rust 后端（`src-tauri/`）

| 文件路径 | 改动类型 | 职责说明 |
| :--- | :---: | :--- |
| `src-tauri/Cargo.toml` | 修改 | 按目标平台条件配置 `rapidocr-core`、`ort`、`ndarray`、`image`、`dirs` 与 `cc`；Apple Silicon 启用 `CoreML`，Windows 启用 `DirectML`，Intel Mac 跳过 `ort-sys` 改走原生 Vision 桥接。 |
| `src-tauri/build.rs` | 修改 | 在 `x86_64-apple-darwin` 目标下自动编译 `src/ocr/macos_vision.m` 并链接 `Foundation` / `CoreGraphics` / `Vision` 框架，保障 `universal-apple-darwin` 打包通过。 |
| `src-tauri/src/main.rs` | 修改 | 注册 `OcrTaskRegistry` 状态及 `ocr_get_languages`、`ocr_detect_anchors`、`ocr_grab_preview_frame`、`ocr_start_task`、`ocr_cancel_task` 5 个 Tauri 命令。 |
| `src-tauri/src/media/demux.rs` | 修改 | 修复 `describe_streams()` 直接从 `stream.parameters().id()` 读取编码名，使 VobSub/PGS 等位图字幕轨能被正确识别。 |
| `src-tauri/src/media/accel.rs` | 修改 | 修复 `HardwareDecoder` 中 `opaque` 堆内存泄漏、不支持硬解的 10-bit/4:4:4 规格自动无损回退软解、回传帧保留 `pkt_pos`/色彩空间元数据及目标缓冲安全复用。 |
| `src-tauri/src/media/video.rs` | 修改 | 硬解激活时收敛帧级并发线程上限（`<= 3`）以大幅降低显存池占用与跳转延迟，并在中途回退软解时跳过冗余帧拷贝。 |
| `src-tauri/src/ocr/mod.rs` | 新增 | OCR 模块入口、Tauri IPC 命令封装、`OcrAnchor` / `OcrRoi` / `OcrEvent` 类型定义（带 `ts-rs` 导出）、任务注册表与单帧预览解码。 |
| `src-tauri/src/ocr/engine.rs` | 新增 | 双模式硬件加速 OCR 会话：提供轻量仅检测（`detect_boxes_only`）、免检测批量单行识别（`FastLineRecognizer` / `recognize_line_batch`）、完整检测+识别（`recognize_rgb`）、逐字符 CTC 低置信噪点剥离与离群杂框过滤；内置 Intel Mac `Vision.framework` 兼容层。 |
| `src-tauri/src/ocr/macos_vision.m` | 新增 | 仅在 `x86_64-apple-darwin` 编译的 Objective-C 桥接，调用 macOS 系统内置 `VNRecognizeTextRequest`。 |
| `src-tauri/src/ocr/preprocess.rs` | 新增 | VobSub 调色板字芯/描边分离与自动裁边白边填充；子矩形直接 `YUV420P / NV12 / GRAY8 -> RGB` 转换（避免全帧 `swscale`）；前景描边字芯掩码、`GridBBox` 局部存在性检测与单行横向字形紧致裁剪。 |
| `src-tauri/src/ocr/hardsub.rs` | 新增 | 硬字幕两阶段识别管线：Stage 1 关键帧自动锚点探测与聚类（含静态台标剔除）+ Stage 2 锚点锁定免检测批量识别（含硬件帧回传节流、冻结锚点局部追踪与毫秒级二分起止定位）+ 手动 ROI 回退管线。 |
| `src-tauri/src/ocr/vobsub.rs` | 新增 | VobSub / PGS 位图字幕流直接分离解码（设置 `pkt_timebase` 与稳健 PTS 回退）、预处理与连续同句/淡入 SPU 包实时归并。 |
| `src-tauri/src/ocr/postprocess.rs` | 新增 | 文本清洗（去除中日韩字符间多余空格同时保留西文词间距）、孤立数字/问号乱码过滤、两阶段 Levenshtein 相似度去重合并、渐显片段吸收、台标水印剔除与标准 UTF-8 SRT 格式化输出。 |

### 2. 前端与多语言（`src/`）

| 文件路径 | 改动类型 | 职责说明 |
| :--- | :---: | :--- |
| `src/App.svelte` | 修改 | 在工具栏「提取内嵌软字幕」按钮紧邻右侧新增 OCR 图标按钮，点击弹出原生系统菜单（点击外部即关）。 |
| `src/lib/frontend/Playback.ts` | 修改 | 新增 `PlaybackCommands.ocrSubtitles`，自动区分硬字幕与 VobSub 轨道并在识别完成后无缝导入编辑器时间轴。 |
| `src/lib/WindowMenu.ts` | 修改 | 将 OCR 转换命令接入应用顶部原生菜单栏。 |
| `src/lib/API.ts` | 修改 | 新增 `ocrGetLanguages`、`ocrDetectAnchors`、`ocrGrabPreviewFrame`、`ocrStartTask`、`ocrCancelTask` 前端调用封装。 |
| `src/lib/dialog/OcrDialog.svelte` | 新增 | Carbon 风格 OCR 配置与进度弹窗：支持硬字幕/VobSub 模式切换、语言选择、默认开启的「自动探测字幕范围」及预览锚点可视化、手动 ROI 拖拽、预览时间点快进/定位、实时进度/倍速/取消与右上角关闭按钮。 |
| `src/lib/dialog/index.ts` | 修改 | 注册 `Dialog.ocr` 对话框入口。 |
| `src/lib/core/OcrUtils.ts` | 新增 | 位图字幕编码判断、ROI 边界约束、SRT 解析转 `Subtitles` 模型工具函数。 |
| `src/lib/bindings/Ocr*.ts` | 新增 | 与 Rust 后端 `ts-rs` 严格对齐的 TypeScript 类型定义。 |
| `src/locales/{zh-cn,zh-tw,en}.json` | 修改 | 完整补齐简中、繁中、英文三语本地化文案（键值 100% 对称）。 |
| `src/tests/OcrUtils.test.ts` | 新增 | 前端位图轨筛选、ROI 约束与 SRT 解析单元测试。 |

---

## 三、核心技术与架构解析

### 1. 硬字幕两阶段极速识别架构（参考望言 OCR `SubtitleOCR` 思路原生开源实现）

传统硬字幕 OCR 慢的原因主要有两个：**每帧都跑昂贵的 2D 文本检测网络（DBNet，占 ~85% 耗时）**，以及**全片逐帧解码并把整张 1080p 画面转成 RGB**。本分支采用两阶段管线彻底消除这两大瓶颈：

```mermaid
flowchart LR
    A["输入视频 & 起止时间范围"] --> B["Stage 1: 区间加密抽帧预探测\n(16~60帧, 仅跑DBNet检测)"]
    B --> C["双行粘连框拆分 + 伴随行聚类\n剔除台标, 锁定 1~2 条 OcrAnchor"]
    C --> D["Stage 2: 跳转起点 & 锚点扫描\n(到终点即停, 零全帧RGB)"]
    D --> E["横向紧致裁剪 + 贯通网格剔除\n无字0.02ms跳过 / 有字裁去背景"]
    E --> F["局部GridBBox冻结锚点追踪\n+ 毫秒级二分锁定起止帧"]
    F --> G["8帧静态宽桶批量识别\n+ 短词/中置信按需DBNet二次验真"]
    G --> H["横杠/网格词过滤 + 两阶段去重\n输出 UTF-8 SRT 导入编辑区"]
```

1. **Stage 1：自动双行锚点预探测（`probe_subtitle_anchors` + `cluster_boxes_into_anchors`）**
   - 在用户选定的 `[startTime, endTime]` 区间内均匀抽取 16～60 个不同采样时刻（长 GOP 视频自动从前置关键帧前向解码至目标时刻，避免重复落回同一关键帧）。
   - 仅运行检测模型（`PipelineConfig::detection_only()`），自动将高度为单行 `1.70x ~ 2.75x` 的 DBNet 双行粘连检测框拆解为上下两个虚拟单行框，并对紧邻主字幕行上/下方的伴随折行放宽至 `>= 2` 帧命中即可锁定，彻底解决折行双行字幕因出现频率较低只锁到一行的问题；相邻锚点以字形边缘中缝分割，防止上行大字被截断。
2. **Stage 2：起止区间直达 + 免检测批量行识别（`run_anchor_fast_pipeline`）**
   - **起止时间范围裁剪**：起始时间 `> 0.5s` 时直接 `seek_stream` 跳过片头，扫描到达 `endTime` 立即终止解码循环（彻底跳过片尾字幕与演职员表）；VobSub 模式同样支持起止时间范围跳转与截断。
   - **显存回传节流与高频过渡环**：在调用 `HardwareDecoder::transfer_frame`（`VideoToolbox` / `D3D11VA`）之前先读取 `AVFrame::pts()`，以 `32ms`（约 `31 fps`）进入 48 槽惰性环形缓冲：对 24/25/30fps 视频实现**逐帧无遗漏**采样，对 60fps 视频省去 50% 显存回传，同时不增加任何一次额外 OCR 推理。
   - **子矩形直接色彩转换**：对 `YUV420P` / `NV12` / `GRAY8` 等 8-bit 常见格式，直接按需转换单行小矩形区域，彻底消除整张 `1920×1080` 的 `swscale` RGB 转换开销。
   - **单行横向紧致裁剪与上下贯通网格抑制**：在单行锚点条内按列扫描高亮描边字芯，无字幕帧在 `0.02ms` 内直接跳过；若局部区域上下边距与中心笔画密度一致且缺乏突出字芯（如篮筐编网、球场围栏等贯通纹理），在裁剪阶段即直接拦截。
   - **免 DBNet 批量识别 + 按需 DBNet 二次验真**：将紧致单行图按最多 **8 张一批**、高度固定 `48px`、宽度按 **64px 静态桶（192～1280）** 量化后送入 `PP-OCRv6_rec_small.onnx`（复用 `CoreML` / `DirectML` 静态加速图）；对于 `>= 4` 字且高置信度（`>= 0.84`）的清晰台词全程免 DBNet 极速放行，而对短文本（`<= 3` 字）或中等置信度候选自动做 `clamp-to-edge` 扩边后调用 ~1.5ms 轻量 DBNet 验真，背景网格因无 2D 文本响应被直接剔除。
3. **精准时间轴控制与零额外开销起始延迟补偿（避免起始滞后与结尾拖尾）**
   - **局部 `GridBBox` 逆向起始二分 + 跨步长滑动重叠尾**：起始定位仅在新识别字幕的紧凑 `GridBBox` 内部比对笔画出现曲线（22% 早触发阈值），彻底消除运动人物/镜头拖慢二分起点的干扰；空闲粗采样跨步保留 ~130ms 零拷贝重叠帧，防止微弱淡入首帧在粗采样边界被吞没。
   - **子区间量化误差与淡入斜率反向外推补偿（`locate_compensated_onset` / `locate_compensated_offset`）**：根据最后一帧无字时刻 `t0`、首帧检出时刻 `t1` 与视频实时帧周期 `T_frame` 计算无偏半帧与跳帧补偿量（契合 Aegisub 帧间中点打轴规范与 `SubtitleRenderer` 的 `start <= frame.time` 渲染判定，绝不越界污染前一空帧）；对多帧 `\fad` 淡入字幕自动拟合对比度上升斜率反向外推至 `0%` 透明度起点；连续换句时独立解耦前句消失点与后句出现点。
   - **冻结参考帧追踪 + 1.25 秒周期验证切片**：在跳过 OCR 期间不覆盖确认帧锚点，长字幕每 `1.25s` 自动插入零间隙验证切片，防止任何极端场景下的拖尾。

### 2. VobSub / 位图字幕直提管线（`vobsub.rs`）

- 直接读取目标字幕流数据包送入 FFmpeg 内置 `dvdsub` / `pgssub` / `dvbsub` 解码器，显式设置 `set_packet_time_base(timebase)` 确保 `PTS` 与显示时长换算准确。
- 对 `AVSubtitleRect` 的 `PAL8` 调色板位图执行前背景/描边亮度分析，分离高亮字芯与深色描边，自动紧致裁边、小字 2x 双线性放大并填充纯白边距后送入 OCR，大幅提升 DVD/蓝光抗锯齿小字识别率。

### 3. 去噪、横杠/网格误检抑制与文本后处理（`engine.rs` + `postprocess.rs`）

- **逐字符 CTC 置信度清洗**：开启 `return_tokens` 获取每个解码字符的独立概率，精准剥离框边缘与内部低置信误检出的 `?`、横杠符号、孤立数字及竖线符号，同时完整保留 `"真的吗？"`、`"——你要去哪？"`、`"第1集"` 等高置信正常内容。
- **几何横杠与周期网格假字过滤**：专门拦截将篮筐编条、球场边线或栅栏误读为中文纯笔画字符（如独立成行的 `"一"`、`"一一"`、日文长音符 `"ー"`、`"二"`、`"十"`、`"十十"`、`"川"`、`"---"`）或低熵重复栅栏字符（`"llll"`、`"III"`、`"人人人"`）的假字幕行，同时不影响 `"等一下"`、`"ラーメン"`、`"哈哈哈"`、`"一、二、三"` 等真实台词。
- **离群小框剔除与两阶段去重合并**：过滤主字幕行旁明显过小的背景杂框；去标点规范化后合并连续切片、吸收淡入残片、过滤孤立短时噪点并剔除跨多条字幕固定坐标出现的台标水印。

### 4. 自包含多语种引擎与跨平台架构（以 macOS 官方仓库为基准）

- **彻底摆脱系统语言包依赖**：内置开源轻量化 `PP-OCRv6_small`（检测 `9.5 MB` + 识别 `20.3 MB` + 词表 `0.07 MB`，共约 `29.8 MB`），开箱支持简/繁中文、日语、英语、法语、德语、意大利语、西班牙语等 **50+ 语种**。首次使用时自动按需下载并缓存至本地应用数据目录（也支持将 `ocr-models` 放在 `.app/Contents/Resources/ocr-models` 或可执行文件同级目录实现纯离线运行）。
- **macOS Universal（`build-macos.sh`）无缝兼容**：
  - **Apple Silicon (`aarch64-apple-darwin`)**：静态链接 ONNX Runtime 并默认启用 **`CoreML` Execution Provider**（调用 Apple Neural Engine 与 Metal GPU 加速），无外部 `.dylib` 依赖，直接兼容 `mac-repack-test.sh`。
  - **Intel Mac (`x86_64-apple-darwin`)**：由于 `ort-sys` 未提供 Intel Mac 预编译包，通过 `build.rs` 条件编译原生 `Vision.framework` 桥接（`macos_vision.m`），保证 `cargo tauri build --target universal-apple-darwin --bundles app` 一次编过。
- **Windows / Linux**：Windows 自动启用 **`DirectML` (DX12 GPU)** 硬件加速并支持无缝回退至多线程 CPU；Linux 运行多线程 CPU 推理。
- **开源协议合规**：未引入闭源算法库或 GPLv3 冲突二进制，所有新增 Rust 依赖均为 Apache-2.0 / MIT 许可，与 `subtle` 的 GPLv2 协议完全兼容。

---

## 四、构建与测试

### 运行单元测试与代码检查
```bash
# Rust 后端单元测试（涵盖锚点聚类、横向裁剪、二分定位、乱码过滤、VobSub 编码与批量推理）
cd src-tauri && cargo test

# 前端构建、单元测试与 ESLint 检查
pnpm build
pnpm exec vitest run src/tests/OcrUtils.test.ts
pnpm exec eslint src/App.svelte src/lib/API.ts src/lib/dialog/OcrDialog.svelte src/lib/frontend/Playback.ts src/lib/core/OcrUtils.ts
```

### 平台打包
- **macOS 官方通用包（`universal-apple-darwin`）**：
  ```bash
  ./build-macos.sh
  ```
- **Windows 本地构建**：
  ```powershell
  .\build-windows.ps1
  ```
  > 注：ONNX Runtime 本身已完全静态链接进 `subtle.exe`；而 `DirectML.dll` 为微软闭源系统级 DX12 动态库（官方不提供静态 `.lib`）。在 Windows 11 24H2+ 系统中 `C:\Windows\System32\DirectML.dll` 已内置 `1.15.6+`，`subtle.exe` 可单文件直接运行；若拷贝至旧版 Windows 10 机器运行，请一并携带同目录下的 `DirectML.dll`（`1.15.4`）。
