# Lumina — 极速个人本地云相册

单可执行文件、单数据目录、独立模型目录的个人本地云相册系统。专为 **核显 / 纯 CPU** 与 **十万～百万级单库** 设计，零登录即开即用，完整内嵌桌面与移动端自适应 Web 前端，并开放跨平台 **iOS / Android 零重传增量同步协议** 与 **本地/FTP 镜像级增量备份恢复**。

## 便携式目录结构（整体复制即可迁移）

```text
photos/
├── lumina.exe            # 单可执行文件（已内嵌全部 Web 前端，零外部数据库依赖）
├── data/                 # 唯一数据目录（备份/迁移只需拷贝此目录）
│   ├── library.db        # SQLite (WAL 模式)：元数据、EXIF、相册、标签、人物、同步指纹、备份配置与持久化任务队列
│   ├── packs/            # 追加写缩略图/预览图/人脸头像打包文件（避免 Windows NTFS 百万小文件碎片）
│   ├── vectors/          # 量化向量库（1-bit 硬件 POPCNT 粗排 + INT8 精排，百万图常驻内存 < 100MB）
│   ├── fulltext/         # Tantivy + Jieba 中英文全文索引（OCR / 地点 / 标签 / 人物 / 设备 / 文件名）
│   └── originals/        # 原始文件无损归档（按 YYYY/MM/ 组织）
└── models/               # 模型目录（可选：开箱即用基础视觉+中文全文，放入模型即解锁全套 AI）
    ├── onnxruntime.dll   # ONNX Runtime 动态库（Windows 附带 DirectML.dll 解锁核显加速）
    ├── clip/             # image_encoder.onnx + text_encoder.onnx + tokenizer.json [+ config.json]
    ├── ocr/              # det.onnx + rec.onnx + dict.txt (RapidOCR / PP-OCRv4/v5)
    ├── face/             # det.onnx (SCRFD) + rec.onnx (w600k_mbf.onnx / ArcFace)
    ├── geo/              # 可选 cities500.txt (GeoNames) 升级全球 20 万+ 精细地标
    └── tools/            # 可选 ffmpeg.exe 用于视频多关键帧抽帧与 AI 检索
```

## 快速启动

```powershell
# 默认监听 0.0.0.0:8088（局域网手机/电脑均可直接访问），可在网页随时热切换为仅本机访问
.\lumina.exe

# 首次换新电脑推荐加 --autotune：启动前自动实测本机 CPU 多并发与 DirectML 核显最优配置并按硬件指纹持久化
.\lumina.exe --autotune

# 仅限本机访问或自定义目录与端口
.\lumina.exe --data D:\MyPhotosData --models D:\MyModels --local-only --port 8088
```

启动后浏览器打开 `http://127.0.0.1:8088` 或控制台打印的局域网地址即可使用，将照片或整个文件夹拖入浏览器窗口即可极速入库。

## 核心搜索与功能特性

- **自然语言自动拆解**：`去年夏天在东京拍的拉面`、`2024年5月 收藏 横图`、`最近30天 视频`
- **精确组合筛选**：`ocr:发票`、`person:张三 -person:李四`、`loc:北京`、`camera:sony`、`type:video`、`orient:portrait`、`is:fav`、`after:2024-01-01 before:2024-12-31`、`-截图`
- **视频多关键帧检索与秒级定位**：原生解析 MP4/MOV `creation_time` 与 ISO 6709 GPS，FFmpeg 多关键帧去重抽帧 + 联合 SigLIP 2 / OCR / 人脸索引，命中结果点击直达对应秒数。
- **跨机自适应硬件引擎**：按机器硬件指纹独立保存性能配置，支持无锁多实例会话池 + DirectML 固定批次微批处理，网页端支持一键性能自校准与高级手动热重载。
- **增量备份与镜像级恢复**：支持本地/NAS SMB 共享目录与纯 Rust 流式 FTP 增量备份、定时自动增量、过期快照 GC；备份和恢复均支持自由勾选是否包含全部索引（含索引全量恢复后保持 `quick_hash` / `cloud_asset_id` / 全部向量与缩略图 / 搜索历史无缝接续，免重跑 AI 且手机端继续零重传同步）。

---

## iOS / Android 原生客户端增量同步对接指南

专为 **换新手机（iCloud / 手机搬家）**、**卸载重装 App**、**跨 iOS/Android 换机** 设计，彻底避免“把几万张旧照片全量重传再让服务端去重”。

### 1. 跨平台 128 KiB 采样指纹 `quick_hash` 规范

```text
quick_hash = hex_lower(SHA-256(
    u64_little_endian(file_size)
    || file_bytes[0 .. min(65536, file_size)]
    || (if file_size > 65536: file_bytes[file_size - min(65536, file_size - 65536) .. file_size] else empty)
))
```

- 仅读取文件头尾各 64 KiB（共最多 128 KiB），4 GB 4K 视频仅需 **< 0.5 ms**；
- 即使安卓换机修改了文件名、目录和修改时间，只要原文件字节未变即可 100% 精准识别并跳过。

#### Swift (iOS 原生 `CryptoKit`，零外部依赖)
```swift
import CryptoKit
import Foundation

func computeQuickHash(fileURL: URL) throws -> String {
    let chunk: UInt64 = 65536
    let fh = try FileHandle(forReadingFrom: fileURL)
    defer { try? fh.close() }
    let size = try fh.seekToEnd()
    var hasher = SHA256()
    var leSize = size.littleEndian
    withUnsafeBytes(of: &leSize) { hasher.update(bufferPointer: $0) }

    try fh.seek(toOffset: 0)
    let headLen = Int(min(size, chunk))
    if headLen > 0, let head = try fh.read(upToCount: headLen) {
        hasher.update(data: head)
    }
    if size > chunk {
        let tailLen = Int(min(size - chunk, chunk))
        try fh.seek(toOffset: size - UInt64(tailLen))
        if let tail = try fh.read(upToCount: tailLen) {
            hasher.update(data: tail)
        }
    }
    return hasher.finalize().map { String(format: "%02x", $0) }.joined()
}
```

#### Kotlin (Android 原生 `MessageDigest`，零外部依赖)
```kotlin
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.MessageDigest

fun computeQuickHash(file: java.io.File): String {
    val chunk = 65536L
    val size = file.length()
    val md = MessageDigest.getInstance("SHA-256")
    val hdr = ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN).putLong(size).array()
    md.update(hdr)

    RandomAccessFile(file, "r").use { raf ->
        val headLen = minOf(size, chunk).toInt()
        if (headLen > 0) {
            val head = ByteArray(headLen)
            raf.seek(0)
            raf.readFully(head)
            md.update(head)
        }
        if (size > chunk) {
            val tailLen = minOf(size - chunk, chunk).toInt()
            val tail = ByteArray(tailLen)
            raf.seek(size - tailLen)
            raf.readFully(tail)
            md.update(tail)
        }
    }
    return md.digest().joinToString("") { "%02x".format(it) }
}
```

### 2. 核心同步接口

| 接口 | 用途 |
| :--- | :--- |
| `GET /api/sync/state` | 获取服务端总照片数、最新拍摄时间戳 `latest_taken_at_ms` 与已知 `cloud_ids_count` |
| `GET /api/sync/cloud-ids` | 一次性拉取全部 `cloud_asset_id -> photo_id` 映射（gzip 压缩，适合同 Apple ID 新 iPhone 毫秒级本地比对 `PHCloudIdentifier`） |
| `POST /api/upload/reconcile` | 批量零重传对账（每批最多 2000 条），按 `blake3 → cloud_id → quick_hash → 元数据精确匹配` 返回 `skip` / `need_quick_hash` / `upload`，命中时自动回填 `cloud_asset_id` |
| `POST /api/upload/direct` | 小文件单请求上传，表单额外支持 `cloud_asset_id`、`last_modified_ms`、`album_name` |
| `POST /api/upload/init` | 大文件分片续传初始化，JSON 支持 `cloud_asset_id`、`quick_hash`、`blake3`、`total_size`、`last_modified_ms`（已存在直接秒传返回 `duplicate: true`，断点自动返回 `resumed: true` + `received_bytes`） |

#### `POST /api/upload/reconcile` 请求与响应示例
```json
// Request
{
  "items": [
    {
      "client_id": "PHAsset-local-id-or-MediaStore-id",
      "cloud_id": "optional-PHCloudIdentifier-stringValue",
      "filename": "IMG_4821.HEIC",
      "file_size": 3456789,
      "taken_at_ms": 1735190400000,
      "width": 4032,
      "height": 3024,
      "quick_hash": "optional-64hex-sha256",
      "is_cloud_stub": false
    }
  ],
  "loose_transcode_match": false
}

// Response
{
  "results": [
    { "client_id": "PHAsset-local-id-or-MediaStore-id", "action": "skip", "photo_id": 42, "match_by": "cloud_id" }
  ],
  "summary": { "skip": 1, "need_quick_hash": 0, "upload": 0 },
  "latest_taken_at_ms": 1735200000000,
  "total_library_photos": 12480
}
```

### 3. 推荐移动端同步策略
- **日常增量**：手机本地 SQLite 记录已同步的 `localIdentifier` / `MediaStore._ID`，每次只对本地差集新增文件上传（~20 ms，不扫旧图）。
- **换新手机 / 卸载重装（首次建账）**：
  - **iOS**：先批量获取 `PHCloudIdentifier` + `PHAsset` 元数据（标记未下载原图的云端照片 `is_cloud_stub: true`），调用 `POST /api/upload/reconcile` 直接跳过 `a~f`（**0 字节触发 iCloud 下载原图**），仅下载并上传 `g, i, j`。
  - **Android**：先传元数据批量对账，对返回 `need_quick_hash` 的改名/重名项（或直接统一对全部文件）计算 128 KiB `quick_hash` 再对账，0 字节重传旧图，仅上传 `g, i, j`，并将全部 `skip` 项写入本机已同步表。

---

## 构建说明

```powershell
cargo build --release
# 生成单可执行文件：target\release\lumina.exe
```
