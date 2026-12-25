# Lumina — 极速个人本地云相册

单可执行文件、单数据目录、独立模型目录的个人本地云相册系统。专为 **核显 / 纯 CPU** 与 **十万～百万级单库** 设计，零登录即开即用，完整内嵌高性能 Web 前端。

## 便携式目录结构（整体复制即可迁移）

```text
photos/
├── lumina.exe            # 单可执行文件（已内嵌全部 Web 前端，零外部数据库依赖）
├── data/                 # 唯一数据目录（备份/迁移只需拷贝此目录）
│   ├── library.db        # SQLite (WAL 模式)：元数据、EXIF、相册、标签、人物、持久化任务队列
│   ├── packs/            # 追加写缩略图/预览图/人脸头像打包文件（避免 Windows NTFS 百万小文件碎片）
│   ├── vectors/          # 量化向量库（1-bit 硬件 POPCNT 粗排 + INT8 精排，百万图常驻内存 < 100MB）
│   ├── fulltext/         # Tantivy + Jieba 中英文全文索引（OCR / 地点 / 标签 / 人物 / 设备 / 文件名）
│   └── originals/        # 原始文件无损归档（按 YYYY/MM/ 组织）
└── models/               # 模型目录（可选：开箱即用基础视觉+中文全文，放入模型即解锁全套 AI）
    ├── onnxruntime.dll   # ONNX Runtime 动态库（Windows 支持 OpenVINO / DirectML 核显 / CPU AVX2）
    ├── clip/             # image_encoder.onnx + text_encoder.onnx + tokenizer.json [+ config.json]
    ├── ocr/              # det.onnx + rec.onnx + dict.txt (RapidOCR / PP-OCRv4/v5)
    ├── face/             # det.onnx (SCRFD) + rec.onnx (w600k_mbf.onnx / ArcFace)
    ├── geo/              # 可选 cities500.txt (GeoNames) 升级全球 20 万+ 精细地标
    └── tools/            # 可选 ffmpeg.exe 用于视频封面抽帧
```

## 快速启动

```powershell
# 默认使用当前目录下的 ./data 与 ./models，监听 127.0.0.1:8088
.\lumina.exe

# 自定义目录与端口（局域网访问可将 --host 设为 0.0.0.0）
.\lumina.exe --data D:\MyPhotosData --models D:\MyModels --host 0.0.0.0 --port 8088
```

启动后浏览器打开 `http://127.0.0.1:8088` 即可直接使用，将照片或整个文件夹拖入浏览器窗口即可极速入库。

## 核心搜索语法示例

- **自然语言自动拆解**：`去年夏天在东京拍的拉面`、`2024年5月 收藏 横图`、`最近30天 视频`
- **精确组合筛选**：
  - `ocr:发票` — 仅检索图内 OCR 文字
  - `person:张三 -person:李四` — 含张三但不含李四
  - `loc:北京` / `camera:sony` / `lens:35mm` / `tag:旅行`
  - `type:raw` / `type:video` / `orient:portrait` / `is:fav`
  - `after:2024-01-01 before:2024-12-31`
  - `-截图` — 排除关键词
- **以图搜图 & 相似清理**：点击搜索框右侧相机图标上传参考图找相似；左侧「相似与连拍清理」一键清理连拍废片。
- **视频多关键帧检索与秒级定位**：
  - 自动解析手机拍摄 MP4/MOV 的原生拍摄时间（`creation_time`）与 GPS 定位（`©xyz` ISO 6709），支持按时间与离线地图检索；
  - 后台借助便携 `models/tools/ffmpeg.exe` 按关键帧快速采样并用 256 维视觉特征自动去重静止画面，对有效场景帧联合运行 SigLIP 2 语义、RapidOCR 文字识别与跨帧去重人脸聚类；
  - 搜索命中视频时自动携带命中秒数（如 `▶ 00:06`），点开灯箱直接跳转至命中画面，右侧提供可点击的视频关键帧时间轴。

## 构建说明

```powershell
cargo build --release
# 生成单可执行文件：target\release\lumina.exe
```
