# Pull Request 说明（`ocr-included`）

> 可在 GitHub / GitHub Desktop 创建 Pull Request 时直接复制下方内容作为 PR 正文；详细技术架构与实现细节已随分支附于 [`doc/OCR_FEATURE_GUIDE.md`](./OCR_FEATURE_GUIDE.md) 与 [`doc/HARDWARE_DECODER_IMPROVEMENTS.md`](./HARDWARE_DECODER_IMPROVEMENTS.md)。

---

## 建议 PR 标题

`feat(ocr, media): add burned-in & VobSub subtitle OCR pipelines and harden HardwareDecoder`

---

## 变更概述

本次 PR 为 `subtle` 新增两项内嵌字幕 OCR 转换能力（识别结果自动清洗合并为标准 UTF-8 **SRT** 并直接导入当前可编辑字幕轨，对原有“提取内嵌软字幕”功能零回归），同时对底层媒体模块中的 `demux` 轨道编码识别与 `HardwareDecoder` 硬件解码器进行了全面修复与优化。

所有改动均以 **macOS 官方通用构建（`build-macos.sh` / `--target universal-apple-darwin`）** 与 **GPLv2 开源协议兼容** 为基准设计，同时完整兼容 Windows 与 Linux。

---

## 一、新增核心功能：硬字幕与 VobSub 位图字幕 OCR 转换

详细架构文档见：[**`doc/OCR_FEATURE_GUIDE.md`**](./OCR_FEATURE_GUIDE.md)

### 1. UI 入口与交互（Carbon 风格对齐）
- **工具栏与菜单入口**：在顶部工具栏 **「提取内嵌软字幕」** 紧邻右侧新增 **「字幕 OCR 识别转换」** 按钮（原生系统弹出菜单，支持点击外部或 `Esc` 关闭），自动区分 **「识别硬字幕 (OCR)」** 与 **「提取并识别 VobSub 字幕」**（无位图字幕轨时自动禁用并提示）。
- **轻量配置与进度控制（`OcrDialog.svelte`）**：
  - **自包含多语种识别**：内置开源轻量化 `PP-OCRv6_small` ONNX 模型（总计约 `30 MB`，按需自动缓存或离线放置），无需系统安装任何 OS 语言包即可识别简/繁中文、日语、英语、法语、德语、意大利语、西班牙语及多语混合（50+ 语种）。
  - **起止时间轴范围选择**：支持设置识别起止时间戳（默认自动带入编辑器已设置的入点/出点，也支持一键将预览画面当前时间设为起点或终点），轻松跳过片头 OP、片尾演职员表。
  - **自动字幕行探测 + 手动 ROI 选区**：默认开启自动探测（无需手动框选，支持提前一键预览锁定的单行/双行锚点），也可随时切换为 8 控制点可拖拽/缩放的手动矩形 ROI。
  - **实时状态与随时取消**：实时展示进度百分比、当前处理时间戳、已识别条数与处理倍速（如 `15.2x`），支持随时取消并立即通过 RAII 释放线程与内存缓冲。

### 2. 硬字幕两阶段高速低占用管线（`src-tauri/src/ocr/hardsub.rs`）
- **Stage 1 区间加密抽帧与双行锚点锁定**：在选定时间范围内均匀抽取 16～60 个采样时刻（仅跑轻量 DBNet 检测、不跑识别）；自动拆分 DBNet 粘连的双行合并框、识别低频折行第二行及双语上下双行，并自动剔除固定角落台标水印。
- **Stage 2 锚点锁定免检测批量识别**：
  - 在 GPU→CPU 帧回传前按 `AVFrame::pts()` 节流，60fps 视频直接省去约 75% 冗余显存回传；直接对子矩形执行 `YUV420P / NV12 / GRAY8 -> RGB` 转换，杜绝全帧 1080p `swscale` 开销。
  - 锚点行横向紧致裁剪（无字幕帧 `0.02 ms` 跳过），按 **8 帧一批 + 64px 静态宽度分桶** 送入识别网络（Apple Silicon `CoreML` / Windows `DirectML` / 多线程 CPU）。
  - **多重抗背景网格/横杠误检**：结合上下边距贯通纹理拦截、短文本/中置信候选 ~1.5ms 按需 DBNet 2D 二次验真，以及纯横杠/几何网格假字过滤（如篮筐编条误识出的 `"一"`、`"一一"`、`"ー"`、`"十"`、`"川"` 等），大幅降低无字幕画面的误触发。
  - **冻结参考帧局部 `GridBBox` 追踪 + 毫秒级二分回溯 + 1.25s 周期切片**：精准锁定每条字幕出现与消失的毫秒级边界，彻底避免复杂静止背景或淡出导致的字幕拖尾拉长。

### 3. VobSub / PGS 位图字幕直提管线（`src-tauri/src/ocr/vobsub.rs`）
- **严禁解码视频流**：直接解复用 `dvd_subtitle`（`S_VOBSUB`）、`hdmv_pgs_subtitle`、`dvb_subtitle`、`xsub` 位图数据包与精确时间戳。
- **调色板字芯/描边分离预处理**：自动分析 `PAL8` 调色板前背景与深色描边，紧致裁边、小字 2x 双线性放大并填充纯白边距，显著提升抗锯齿小字识别率。
- **顺带修复 `demux.rs` 轨道编码名缺失**：修复原 `describe_streams()` 未打开解码器时 `codec()` 恒为 `None` 的问题，改为直接读取 `stream.parameters().id().name()`。

---

## 二、`HardwareDecoder`（硬件解码模块）专项审计与修复

详细审计与技术说明文档见：[**`doc/HARDWARE_DECODER_IMPROVEMENTS.md`**](./HARDWARE_DECODER_IMPROVEMENTS.md)

针对 `src-tauri/src/media/accel.rs` 与 `src-tauri/src/media/video.rs` 结合 FFmpeg 7.1 源码排查并修复了 5 项跨平台问题（macOS `VideoToolbox` 与 Windows `D3D11VA` 均适用）：

1. **消除 `AVCodecContext::opaque` 堆内存泄漏**：移除原先 `Box::into_raw(GetFormatCallbackContext)` 永不释放的裸指针分配，改为直接委托 FFmpeg 原生 `avcodec_default_get_format`，零泄漏、零悬垂指针风险。
2. **支持 10-bit H.264 (`Hi10P`) / `4:4:4` 等硬解不支持规格自动回退软解**：不再在硬解像素格式缺失时返回 `AV_PIX_FMT_NONE` 报错中断，并新增 `HardwareDecoder::is_hw_frame()` 判断，软解回退帧零拷贝安全直通，不再触发 `av_hwframe_transfer_data` 的 `EINVAL` 崩溃。
3. **补齐回传帧元数据拷贝（`av_frame_copy_props`）**：修复硬解模式下回传至 CPU 的帧丢失 `pkt_pos`（原恒为 `-1`）以及丢失 BT.709 / Full-Range 色彩空间标记导致 `sws_scale` 预览偏色的问题。
4. **加固目标帧跨帧复用校验**：在跨帧原地复用 CPU 缓冲时校验宽高、`sw_format` 与 `av_frame_is_writable`，兼顾平时零分配与中途分辨率/位深切换的安全性。
5. **收敛硬解模式下的 `FF_THREAD_FRAME` 线程上限（`<= 3`）**：避免硬解开启时分配 16 张冗余 GPU 纹理表面（降低约 40% 显存池占用）、消除多线程争抢同一把硬件设备锁及 16 帧流水线缓冲延迟，使硬解模式下的时间轴跳转更跟手（纯 CPU 软解仍保持最高 16 线程不变）。

---

## 三、跨平台构建与协议合规说明

- **macOS `universal-apple-darwin` 兼容**：
  - `aarch64-apple-darwin`（Apple Silicon）：静态链接 `ort` + `CoreML`（调用 ANE / Metal 加速），无外部 `.dylib` 依赖。
  - `x86_64-apple-darwin`（Intel Mac）：由于 `ort-sys` 无 Intel Mac 预编译静态包，`build.rs` 自动条件编译 `src/ocr/macos_vision.m` 调用系统原生 `Vision.framework`，确保 `./build-macos.sh` 双架构通用包平滑构建。
- **开源协议合规**：所有新增 Rust 依赖均为 MIT / Apache-2.0 许可，未引入任何闭源库或 GPLv3 冲突组件，完全契合仓库 **GPLv2** 协议。
- **多语言完整对齐**：`src/locales/zh-cn.json`、`zh-tw.json`、`en.json` 三语词条 100% 对齐。

---

## 四、测试与验证清单

- [x] `cargo test`：**60 / 60** 项后端单元测试全部通过（含新增的 `accel` 硬解回退/元数据测试、双行锚点拆分聚类测试、起止时间范围测试、网格/横杠误检过滤测试、两阶段去重合并测试与 `ts-rs` 绑定校验）
- [x] `pnpm build`（Vite 前端生产构建）：零错误通过
- [x] `pnpm exec vitest run`：前端 OCR 工具与 SRT 导入测试全部通过
- [x] `pnpm exec eslint`：所有新增与修改的前端代码零报错、零警告
- [x] 原有「提取内嵌软字幕」及字幕编辑/时间轴交互回归验证正常
