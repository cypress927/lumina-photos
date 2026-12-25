import { escapeHtml, formatBytes, toast } from './api.js';

const CHUNK_SIZE = 4 * 1024 * 1024; // 4 MiB chunks for large videos / RAWs
const DIRECT_LIMIT = 8 * 1024 * 1024; // Fast single-request upload <= 8 MiB
const CONCURRENCY = 4;

const MEDIA_EXTS = new Set([
  'jpg', 'jpeg', 'png', 'webp', 'avif', 'gif', 'bmp', 'tif', 'tiff', 'heic', 'heif',
  'arw', 'cr2', 'cr3', 'nef', 'nrw', 'dng', 'orf', 'rw2', 'raf', 'pef', 'srw',
  'mp4', 'mov', 'm4v', 'webm', 'mkv', 'avi', '3gp',
]);

function isSupportedMedia(file) {
  if (!file || !file.name) return false;
  if (file.type && (file.type.startsWith('image/') || file.type.startsWith('video/'))) return true;
  const ext = file.name.split('.').pop()?.toLowerCase() || '';
  return MEDIA_EXTS.has(ext);
}

export class UploadManager {
  constructor(onCompleteBatch) {
    this.onCompleteBatch = onCompleteBatch;
    this.queue = [];
    this.active = 0;
    this.paused = false;
    this.completedCount = 0;
    this.dupCount = 0;
    this.errCount = 0;
    this.totalCount = 0;
    this.uploadedBytes = 0;
    this.startTime = 0;

    this.drawer = document.getElementById('upload-drawer');
    this.summaryEl = document.getElementById('upload-summary');
    this.fillEl = document.getElementById('upload-overall-fill');
    this.listEl = document.getElementById('upload-list');
    this.pauseBtn = document.getElementById('upload-pause-btn');
    this.closeBtn = document.getElementById('upload-close-btn');

    this.pauseBtn.addEventListener('click', () => {
      this.paused = !this.paused;
      this.pauseBtn.textContent = this.paused ? '继续' : '暂停';
      if (!this.paused) this.pump();
    });
    this.closeBtn.addEventListener('click', () => {
      this.drawer.classList.add('hidden');
    });

    this.bindInputs();
    this.bindDragDrop();
  }

  bindInputs() {
    const fileInput = document.getElementById('file-upload-input');
    const folderInput = document.getElementById('folder-upload-input');

    fileInput.addEventListener('change', () => {
      if (fileInput.files?.length) {
        this.enqueueFiles(Array.from(fileInput.files).map((f) => ({ file: f, albumName: null })));
        fileInput.value = '';
      }
    });

    folderInput.addEventListener('change', () => {
      if (folderInput.files?.length) {
        const items = Array.from(folderInput.files).map((f) => {
          const rel = f.webkitRelativePath || '';
          const parts = rel.split('/').filter(Boolean);
          const albumName = parts.length >= 2 ? parts[0] : null;
          return { file: f, albumName };
        });
        this.enqueueFiles(items);
        folderInput.value = '';
      }
    });
  }

  bindDragDrop() {
    const overlay = document.getElementById('drop-overlay');
    let dragDepth = 0;

    window.addEventListener('dragenter', (e) => {
      if (!e.dataTransfer?.types?.includes('Files')) return;
      e.preventDefault();
      dragDepth++;
      overlay.classList.remove('hidden');
    });
    window.addEventListener('dragover', (e) => {
      if (!e.dataTransfer?.types?.includes('Files')) return;
      e.preventDefault();
    });
    window.addEventListener('dragleave', (e) => {
      if (!e.dataTransfer?.types?.includes('Files')) return;
      dragDepth = Math.max(0, dragDepth - 1);
      if (dragDepth === 0) overlay.classList.add('hidden');
    });
    window.addEventListener('drop', async (e) => {
      if (!e.dataTransfer?.types?.includes('Files')) return;
      e.preventDefault();
      dragDepth = 0;
      overlay.classList.add('hidden');

      const entries = Array.from(e.dataTransfer.items || [])
        .map((it) => it.webkitGetAsEntry?.())
        .filter(Boolean);

      if (entries.length > 0) {
        const collected = [];
        for (const entry of entries) {
          await this.traverseEntry(entry, entry.isDirectory ? entry.name : null, collected);
        }
        this.enqueueFiles(collected);
      } else if (e.dataTransfer.files?.length) {
        this.enqueueFiles(Array.from(e.dataTransfer.files).map((f) => ({ file: f, albumName: null })));
      }
    });
  }

  async traverseEntry(entry, rootAlbum, out) {
    if (entry.isFile) {
      await new Promise((resolve) => {
        entry.file(
          (file) => {
            out.push({ file, albumName: rootAlbum });
            resolve();
          },
          () => resolve()
        );
      });
    } else if (entry.isDirectory) {
      const reader = entry.createReader();
      const readAll = async () => {
        const batch = await new Promise((resolve) => reader.readEntries(resolve, () => resolve([])));
        if (batch.length === 0) return;
        for (const child of batch) {
          await this.traverseEntry(child, rootAlbum || entry.name, out);
        }
        await readAll();
      };
      await readAll();
    }
  }

  enqueueFiles(rawItems) {
    const valid = rawItems.filter((it) => isSupportedMedia(it.file));
    if (valid.length === 0) {
      toast('未检测到受支持的图片或视频文件');
      return;
    }

    if (this.active === 0 && this.queue.length === 0) {
      this.completedCount = 0;
      this.dupCount = 0;
      this.errCount = 0;
      this.totalCount = 0;
      this.uploadedBytes = 0;
      this.startTime = performance.now();
      this.listEl.innerHTML = '';
    }

    this.drawer.classList.remove('hidden');
    for (const item of valid) {
      const task = {
        file: item.file,
        albumName: item.albumName,
        status: 'pending',
        progress: 0,
        rowEl: null,
      };
      this.queue.push(task);
      this.totalCount++;
      this.appendRow(task);
    }

    this.updateSummary();
    this.pump();
  }

  appendRow(task) {
    // Cap visible rows in drawer to 120 so 10,000-file drops stay 0-lag
    if (this.listEl.childElementCount > 120) {
      this.listEl.removeChild(this.listEl.firstElementChild);
    }
    const row = document.createElement('div');
    row.className = 'upload-row';
    row.innerHTML = `
      <span class="upload-row-name" title="${escapeHtml(task.file.name)}">${escapeHtml(task.file.name)}</span>
      <span class="upload-row-status">排队中</span>
    `;
    this.listEl.appendChild(row);
    task.rowEl = row;
  }

  setRowStatus(task, text, cls = '') {
    if (!task.rowEl) return;
    const st = task.rowEl.querySelector('.upload-row-status');
    if (st) {
      st.textContent = text;
      st.className = `upload-row-status ${cls}`;
    }
  }

  updateSummary() {
    const done = this.completedCount + this.dupCount + this.errCount;
    const pct = this.totalCount > 0 ? Math.round((done / this.totalCount) * 100) : 0;
    this.fillEl.style.width = `${pct}%`;

    const elapsedSec = Math.max(0.2, (performance.now() - this.startTime) / 1000);
    const speed = formatBytes(this.uploadedBytes / elapsedSec);

    if (done >= this.totalCount && this.active === 0) {
      const parts = [`入库 ${this.completedCount} 张`];
      if (this.dupCount > 0) parts.push(`秒传跳过 ${this.dupCount}`);
      if (this.errCount > 0) parts.push(`失败 ${this.errCount}`);
      this.summaryEl.textContent = `上传完成 · ${parts.join(' / ')}`;
    } else {
      this.summaryEl.textContent = `上传中 ${done}/${this.totalCount} (${pct}%) · ${speed}/s`;
    }
  }

  pump() {
    while (!this.paused && this.active < CONCURRENCY && this.queue.length > 0) {
      const task = this.queue.shift();
      this.active++;
      this.processTask(task).finally(() => {
        this.active--;
        this.updateSummary();
        if (this.queue.length === 0 && this.active === 0) {
          this.onCompleteBatch?.(this.completedCount, this.dupCount);
        } else {
          this.pump();
        }
      });
    }
  }

  async processTask(task) {
    try {
      this.setRowStatus(task, '上传中...');
      let result;
      if (task.file.size <= DIRECT_LIMIT) {
        result = await this.uploadDirect(task);
      } else {
        result = await this.uploadChunked(task);
      }
      this.uploadedBytes += task.file.size;
      if (result.duplicate) {
        this.dupCount++;
        this.setRowStatus(task, '已存在(跳过)', 'dup');
      } else {
        this.completedCount++;
        this.setRowStatus(task, '完成 ✓', 'done');
      }
    } catch (err) {
      console.error('Upload error:', err);
      this.errCount++;
      this.setRowStatus(task, '失败', 'err');
    }
  }

  async uploadDirect(task) {
    const fd = new FormData();
    fd.append('file', task.file, task.file.name);
    if (task.albumName) fd.append('album_name', task.albumName);
    if (task.file.lastModified) fd.append('last_modified_ms', String(task.file.lastModified));

    const res = await fetch('/api/upload/direct', { method: 'POST', body: fd });
    if (!res.ok) throw new Error(await res.text());
    return res.json();
  }

  async uploadChunked(task) {
    const initRes = await fetch('/api/upload/init', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        filename: task.file.name,
        total_size: task.file.size,
        album_name: task.albumName,
        last_modified_ms: task.file.lastModified || null,
      }),
    });
    if (!initRes.ok) throw new Error(await initRes.text());
    const initData = await initRes.json();
    if (initData.duplicate) return initData;

    const uploadId = initData.upload_id;
    let offset = 0;
    while (offset < task.file.size) {
      const end = Math.min(offset + CHUNK_SIZE, task.file.size);
      const slice = task.file.slice(offset, end);
      const pct = Math.round((end / task.file.size) * 100);
      this.setRowStatus(task, `${pct}%`);

      const putRes = await fetch(`/api/upload/chunk/${uploadId}?offset=${offset}`, {
        method: 'PUT',
        body: slice,
      });
      if (!putRes.ok) throw new Error(await putRes.text());
      offset = end;
    }

    const doneRes = await fetch(`/api/upload/complete/${uploadId}`, { method: 'POST' });
    if (!doneRes.ok) throw new Error(await doneRes.text());
    return doneRes.json();
  }
}
