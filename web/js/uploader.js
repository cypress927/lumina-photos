import { api, escapeHtml, formatBytes, toast } from './api.js';

const CHUNK_SIZE = 4 * 1024 * 1024; // 4 MiB chunks for resumable large photos / RAWs / videos
const DIRECT_LIMIT = 4 * 1024 * 1024; // Files > 4 MiB use byte-level resumable chunked upload
const CONCURRENCY = 3;
const IDB_MAX_FILE_BYTES = 64 * 1024 * 1024; // Cache files <= 64 MiB in IndexedDB for zero-touch refresh auto-resume
const IDB_MAX_TOTAL_BYTES = 512 * 1024 * 1024; // Cap IndexedDB staging at 512 MiB
const STORAGE_KEY = 'lumina_upload_state_v1';
const RETRY_DELAYS_MS = [1000, 2000, 4000, 8000, 12000, 15000];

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

function makeFileKey(name, size, lastModified) {
  return `${name}|${size}|${lastModified || 0}`;
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

function waitForOnline() {
  if (navigator.onLine !== false) return Promise.resolve();
  return new Promise((resolve) => {
    const onOnline = () => {
      window.removeEventListener('online', onOnline);
      resolve();
    };
    window.addEventListener('online', onOnline);
  });
}

// Lightweight zero-dependency IndexedDB blob cache so queued files survive F5 refresh / tab reopen!
const UploadIDB = {
  dbPromise: null,
  open() {
    if (this.dbPromise) return this.dbPromise;
    if (typeof indexedDB === 'undefined') return Promise.resolve(null);
    this.dbPromise = new Promise((resolve) => {
      try {
        const req = indexedDB.open('lumina_upload_store_v1', 1);
        req.onupgradeneeded = () => {
          const db = req.result;
          if (!db.objectStoreNames.contains('files')) {
            db.createObjectStore('files', { keyPath: 'key' });
          }
        };
        req.onsuccess = () => resolve(req.result);
        req.onerror = () => resolve(null);
      } catch {
        resolve(null);
      }
    });
    return this.dbPromise;
  },
  async put(record) {
    const db = await this.open();
    if (!db) return false;
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('files', 'readwrite');
        tx.objectStore('files').put(record);
        tx.oncomplete = () => resolve(true);
        tx.onerror = () => resolve(false);
      } catch {
        resolve(false);
      }
    });
  },
  async del(key) {
    const db = await this.open();
    if (!db) return;
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('files', 'readwrite');
        tx.objectStore('files').delete(key);
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
      } catch {
        resolve();
      }
    });
  },
  async clear() {
    const db = await this.open();
    if (!db) return;
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('files', 'readwrite');
        tx.objectStore('files').clear();
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
      } catch {
        resolve();
      }
    });
  },
  async getAll() {
    const db = await this.open();
    if (!db) return [];
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('files', 'readonly');
        const req = tx.objectStore('files').getAll();
        req.onsuccess = () => resolve(req.result || []);
        req.onerror = () => resolve([]);
      } catch {
        resolve([]);
      }
    });
  },
};

export class UploadManager {
  constructor(onCompleteBatch) {
    this.onCompleteBatch = onCompleteBatch;
    this.tasks = new Map(); // key -> task
    this.queue = []; // keys waiting to run
    this.active = 0;
    this.paused = false;
    this.resumeWaiters = [];
    this.sessionAdded = 0;
    this.sessionDup = 0;
    this.startTime = 0;
    this.bytesThisRun = 0;
    this.idbBytesUsed = 0;
    this.persistTimer = null;

    this.drawer = document.getElementById('upload-drawer');
    this.summaryEl = document.getElementById('upload-summary');
    this.fillEl = document.getElementById('upload-overall-fill');
    this.listEl = document.getElementById('upload-list');
    this.pauseBtn = document.getElementById('upload-pause-btn');
    this.retryBtn = document.getElementById('upload-retry-btn');
    this.clearBtn = document.getElementById('upload-clear-btn');
    this.closeBtn = document.getElementById('upload-close-btn');
    this.fabBtn = document.getElementById('upload-fab');
    this.fabText = document.getElementById('upload-fab-text');

    this.pauseBtn?.addEventListener('click', () => this.togglePause());
    this.retryBtn?.addEventListener('click', () => this.retryFailed());
    this.clearBtn?.addEventListener('click', () => this.clearFinishedAndPrompt());
    this.closeBtn?.addEventListener('click', () => this.minimizeDrawer());
    this.fabBtn?.addEventListener('click', () => this.openDrawer());

    this.bindInputs();
    this.bindDragDrop();
    this.bindLifecycleEvents();

    // Automatically restore interrupted uploads & persisted queue after refresh or server restart!
    this.restorePersistedState();
  }

  openDrawer() {
    this.drawer?.classList.remove('hidden');
    this.fabBtn?.classList.add('hidden');
    this.renderList();
    this.updateSummary();
  }

  minimizeDrawer() {
    this.drawer?.classList.add('hidden');
    this.syncFab();
  }

  togglePause() {
    this.paused = !this.paused;
    if (this.pauseBtn) this.pauseBtn.textContent = this.paused ? '继续' : '暂停';
    if (!this.paused) {
      const waiters = this.resumeWaiters.splice(0);
      for (const fn of waiters) fn();
      this.pump();
    }
    this.updateSummary();
  }

  waitIfPaused() {
    if (!this.paused) return Promise.resolve();
    return new Promise((resolve) => this.resumeWaiters.push(resolve));
  }

  bindLifecycleEvents() {
    window.addEventListener('online', () => {
      if (this.hasPendingOrRetrying()) {
        toast('网络已恢复，正在自动续传队列...');
        this.retryFailed(true);
      }
    });
    window.addEventListener('offline', () => {
      if (this.active > 0) {
        toast('网络暂时断开，已保留断点，联网后将自动续传');
      }
    });
    window.addEventListener('beforeunload', (e) => {
      if (this.active > 0 || this.queue.length > 0) {
        this.persistManifestNow();
        e.preventDefault();
        e.returnValue = '仍有文件正在上传，刷新后小文件将自动续传、大文件可从断点续传。';
      }
    });
  }

  hasPendingOrRetrying() {
    for (const t of this.tasks.values()) {
      if (['pending', 'uploading', 'retrying', 'err'].includes(t.status)) return true;
    }
    return false;
  }

  bindInputs() {
    const fileInput = document.getElementById('file-upload-input');
    const folderInput = document.getElementById('folder-upload-input');
    const mobileFileInput = document.getElementById('mobile-upload-input');

    const handleFileList = (files) => {
      if (files?.length) {
        this.enqueueFiles(Array.from(files).map((f) => ({ file: f, albumName: null })));
      }
    };

    fileInput?.addEventListener('change', () => {
      handleFileList(fileInput.files);
      fileInput.value = '';
    });

    mobileFileInput?.addEventListener('change', () => {
      handleFileList(mobileFileInput.files);
      mobileFileInput.value = '';
    });

    folderInput?.addEventListener('change', () => {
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
      overlay?.classList.remove('hidden');
    });
    window.addEventListener('dragover', (e) => {
      if (!e.dataTransfer?.types?.includes('Files')) return;
      e.preventDefault();
    });
    window.addEventListener('dragleave', (e) => {
      if (!e.dataTransfer?.types?.includes('Files')) return;
      dragDepth = Math.max(0, dragDepth - 1);
      if (dragDepth === 0) overlay?.classList.add('hidden');
    });
    window.addEventListener('drop', async (e) => {
      if (!e.dataTransfer?.types?.includes('Files')) return;
      e.preventDefault();
      dragDepth = 0;
      overlay?.classList.add('hidden');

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

  async restorePersistedState() {
    let manifest = [];
    try {
      manifest = JSON.parse(localStorage.getItem(STORAGE_KEY) || '[]');
      if (!Array.isArray(manifest)) manifest = [];
    } catch {
      manifest = [];
    }

    const [idbRecords, serverSessions] = await Promise.all([
      UploadIDB.getAll().catch(() => []),
      api.listUploadSessions().catch(() => []),
    ]);

    const idbMap = new Map();
    this.idbBytesUsed = 0;
    for (const rec of idbRecords) {
      if (rec?.key && rec.file) {
        idbMap.set(rec.key, rec);
        this.idbBytesUsed += rec.size || rec.file.size || 0;
      }
    }

    const serverByKey = new Map();
    for (const s of serverSessions) {
      const k = makeFileKey(s.filename, s.total_size, s.last_modified_ms);
      serverByKey.set(k, s);
    }

    let autoResumeCount = 0;
    let needsReselectCount = 0;

    // 1. Restore server-side resumable sessions first (authoritative byte progress across server restarts!)
    for (const s of serverSessions) {
      const key = makeFileKey(s.filename, s.total_size, s.last_modified_ms);
      const cached = idbMap.get(key);
      const task = {
        key,
        filename: s.filename,
        size: s.total_size,
        lastModified: s.last_modified_ms || 0,
        albumName: cached?.albumName || null,
        uploadId: s.upload_id,
        uploadedBytes: s.received_bytes || 0,
        file: cached?.file || null,
        status: cached?.file ? 'pending' : 'needs_reselect',
        statusText: cached?.file
          ? `自动续传 (${Math.round(((s.received_bytes || 0) / Math.max(1, s.total_size)) * 100)}%)`
          : `断点已保留 ${formatBytes(s.received_bytes || 0)}/${formatBytes(s.total_size)}`,
      };
      this.tasks.set(key, task);
      if (cached?.file) {
        this.queue.push(key);
        autoResumeCount++;
      } else {
        needsReselectCount++;
      }
    }

    // 2. Restore any remaining IndexedDB files (e.g. small files queued before refresh)
    for (const [key, rec] of idbMap.entries()) {
      if (this.tasks.has(key)) continue;
      const task = {
        key,
        filename: rec.filename || rec.file.name,
        size: rec.size || rec.file.size,
        lastModified: rec.lastModified || rec.file.lastModified || 0,
        albumName: rec.albumName || null,
        uploadId: null,
        uploadedBytes: 0,
        file: rec.file,
        status: 'pending',
        statusText: '刷新后自动恢复',
      };
      this.tasks.set(key, task);
      this.queue.push(key);
      autoResumeCount++;
    }

    // 3. Restore recent completed/dup/failed manifest entries so progress history stays visible after F5
    for (const item of manifest) {
      if (!item?.key || this.tasks.has(item.key)) continue;
      const wasActive = ['pending', 'uploading', 'retrying'].includes(item.status);
      this.tasks.set(item.key, {
        key: item.key,
        filename: item.filename,
        size: item.size || 0,
        lastModified: item.lastModified || 0,
        albumName: item.albumName || null,
        uploadId: item.uploadId || null,
        uploadedBytes: item.uploadedBytes || 0,
        file: null,
        status: wasActive ? 'needs_reselect' : item.status,
        statusText: wasActive ? '页面刷新中断 · 重选可续传' : (item.statusText || ''),
      });
      if (wasActive) needsReselectCount++;
    }

    if (this.tasks.size > 0) {
      this.renderList();
      this.updateSummary();
      if (autoResumeCount > 0 || needsReselectCount > 0) {
        this.openDrawer();
        if (autoResumeCount > 0) {
          toast(`已恢复 ${autoResumeCount} 个未完成上传任务，正在自动续传...`);
          this.startTime = performance.now();
          this.bytesThisRun = 0;
          this.pump();
        } else if (needsReselectCount > 0) {
          toast(`检测到 ${needsReselectCount} 个大文件断点，重选原文件可接着传`);
        }
      } else {
        this.syncFab();
      }
    }
  }

  async enqueueFiles(rawItems) {
    const valid = rawItems.filter((it) => isSupportedMedia(it.file));
    if (valid.length === 0) {
      toast('未检测到受支持的图片或视频文件');
      return;
    }

    // If starting a fresh run after all prior items completed (and none waiting resume), clean old finished history
    if (this.active === 0 && this.queue.length === 0 && !this.hasNeedsReselect()) {
      this.tasks.clear();
      this.sessionAdded = 0;
      this.sessionDup = 0;
      this.bytesThisRun = 0;
      this.startTime = performance.now();
    } else if (this.active === 0 && this.queue.length === 0) {
      this.startTime = performance.now();
      this.bytesThisRun = 0;
    }

    let resumedMatches = 0;
    for (const item of valid) {
      const f = item.file;
      const key = makeFileKey(f.name, f.size, f.lastModified);
      const existing = this.tasks.get(key);

      if (existing && ['pending', 'uploading', 'retrying'].includes(existing.status) && existing.file) {
        continue; // Already queued
      }

      if (existing && existing.status === 'needs_reselect') {
        resumedMatches++;
      }

      const task = {
        key,
        filename: f.name,
        size: f.size,
        lastModified: f.lastModified || 0,
        albumName: item.albumName || existing?.albumName || null,
        uploadId: existing?.uploadId || null,
        uploadedBytes: existing?.status === 'needs_reselect' ? (existing.uploadedBytes || 0) : 0,
        file: f,
        status: 'pending',
        statusText: existing?.uploadedBytes > 0
          ? `准备续传 (${Math.round((existing.uploadedBytes / Math.max(1, f.size)) * 100)}%)`
          : '排队中',
      };
      this.tasks.set(key, task);
      if (!this.queue.includes(key)) this.queue.push(key);

      // Persist file blob into IndexedDB if within safe size quota so page refresh auto-resumes!
      if (f.size <= IDB_MAX_FILE_BYTES && this.idbBytesUsed + f.size <= IDB_MAX_TOTAL_BYTES) {
        this.idbBytesUsed += f.size;
        UploadIDB.put({
          key,
          filename: f.name,
          size: f.size,
          lastModified: f.lastModified || 0,
          albumName: task.albumName,
          file: f,
        });
      }
    }

    if (resumedMatches > 0) {
      toast(`已匹配 ${resumedMatches} 个断点文件，继续上传剩余分片`);
    }

    this.openDrawer();
    this.schedulePersist();
    this.pump();
  }

  hasNeedsReselect() {
    for (const t of this.tasks.values()) {
      if (t.status === 'needs_reselect') return true;
    }
    return false;
  }

  retryFailed(silent = false) {
    let count = 0;
    for (const t of this.tasks.values()) {
      if (t.status === 'err' && t.file) {
        t.status = 'pending';
        t.statusText = '等待重试';
        if (!this.queue.includes(t.key)) this.queue.push(t.key);
        count++;
      }
    }
    if (count > 0) {
      this.startTime = performance.now();
      this.bytesThisRun = 0;
      if (!silent) toast(`正在重试 ${count} 个失败任务`);
      this.renderList();
      this.updateSummary();
      this.pump();
    } else if (!silent && this.hasNeedsReselect()) {
      document.getElementById('file-upload-input')?.click();
    }
  }

  async clearFinishedAndPrompt() {
    // Cancel any abandoned server sessions only if user explicitly clears while idle
    const hasActive = this.active > 0 || this.queue.length > 0;
    const toRemove = [];
    for (const [key, t] of this.tasks.entries()) {
      if (hasActive) {
        if (['done', 'dup'].includes(t.status)) toRemove.push(key);
      } else {
        if (t.uploadId && t.status === 'needs_reselect') {
          api.cancelUploadSession(t.uploadId).catch(() => {});
        }
        toRemove.push(key);
      }
    }
    for (const k of toRemove) {
      this.tasks.delete(k);
      UploadIDB.del(k);
    }
    if (!hasActive) {
      this.idbBytesUsed = 0;
      UploadIDB.clear();
      localStorage.removeItem(STORAGE_KEY);
      this.drawer?.classList.add('hidden');
      this.fabBtn?.classList.add('hidden');
    } else {
      this.renderList();
      this.updateSummary();
      this.schedulePersist();
    }
  }

  schedulePersist() {
    clearTimeout(this.persistTimer);
    this.persistTimer = setTimeout(() => this.persistManifestNow(), 250);
  }

  persistManifestNow() {
    try {
      const list = Array.from(this.tasks.values())
        .slice(-200)
        .map((t) => ({
          key: t.key,
          filename: t.filename,
          size: t.size,
          lastModified: t.lastModified,
          albumName: t.albumName,
          uploadId: t.uploadId,
          uploadedBytes: t.uploadedBytes,
          status: t.status,
          statusText: t.statusText,
        }));
      localStorage.setItem(STORAGE_KEY, JSON.stringify(list));
    } catch {}
  }

  renderList() {
    if (!this.listEl) return;
    const all = Array.from(this.tasks.values());
    // Show active, retrying, needs_reselect, err first, then recent finished (capped at 120 rows for 0-lag)
    const prio = { uploading: 0, retrying: 1, pending: 2, needs_reselect: 3, err: 4, dup: 5, done: 6 };
    all.sort((a, b) => (prio[a.status] ?? 9) - (prio[b.status] ?? 9));
    const shown = all.slice(0, 120);

    this.listEl.innerHTML = shown
      .map((t) => {
        const pct = t.size > 0 ? Math.min(100, Math.round((t.uploadedBytes / t.size) * 100)) : 0;
        const cls =
          t.status === 'done' ? 'done'
          : t.status === 'dup' ? 'dup'
          : t.status === 'err' ? 'err'
          : t.status === 'needs_reselect' || t.status === 'retrying' ? 'warn'
          : '';
        const actionBtn =
          t.status === 'needs_reselect'
            ? `<button class="btn btn-ghost btn-xs upload-row-act" data-reselect-key="${escapeHtml(t.key)}" title="重新选择该文件从断点续传">续传</button>
               <button class="icon-btn btn-xs" data-cancel-key="${escapeHtml(t.key)}" title="放弃并删除服务端断点">✕</button>`
            : t.status === 'err' && t.file
              ? `<button class="btn btn-ghost btn-xs upload-row-act" data-retry-key="${escapeHtml(t.key)}">重试</button>`
              : '';
        return `<div class="upload-row" data-task-key="${escapeHtml(t.key)}">
          <div class="upload-row-main">
            <span class="upload-row-name" title="${escapeHtml(t.filename)}">${escapeHtml(t.filename)}</span>
            <span class="upload-row-status ${cls}">${escapeHtml(t.statusText || (pct ? `${pct}%` : ''))}</span>
          </div>
          ${actionBtn ? `<div class="upload-row-btns">${actionBtn}</div>` : ''}
        </div>`;
      })
      .join('');

    this.listEl.querySelectorAll('[data-reselect-key]').forEach((btn) => {
      btn.addEventListener('click', () => {
        document.getElementById('file-upload-input')?.click();
      });
    });

    this.listEl.querySelectorAll('[data-cancel-key]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        const k = btn.dataset.cancelKey;
        const t = this.tasks.get(k);
        if (t?.uploadId) {
          await api.cancelUploadSession(t.uploadId).catch(() => {});
        }
        this.tasks.delete(k);
        UploadIDB.del(k);
        this.renderList();
        this.updateSummary();
        this.schedulePersist();
      });
    });

    this.listEl.querySelectorAll('[data-retry-key]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const k = btn.dataset.retryKey;
        const t = this.tasks.get(k);
        if (t && t.file) {
          t.status = 'pending';
          t.statusText = '排队重试';
          if (!this.queue.includes(k)) this.queue.push(k);
          this.renderList();
          this.pump();
        }
      });
    });
  }

  updateRowQuick(task) {
    if (!this.listEl) return;
    const row = this.listEl.querySelector(`[data-task-key="${CSS.escape(task.key)}"]`);
    if (!row) {
      this.renderList();
      return;
    }
    const st = row.querySelector('.upload-row-status');
    if (st) {
      const cls =
        task.status === 'done' ? 'done'
        : task.status === 'dup' ? 'dup'
        : task.status === 'err' ? 'err'
        : task.status === 'needs_reselect' || task.status === 'retrying' ? 'warn'
        : '';
      st.textContent = task.statusText;
      st.className = `upload-row-status ${cls}`;
    }
  }

  updateSummary() {
    let total = 0, done = 0, dup = 0, err = 0, reselect = 0, totalBytes = 0, sentBytes = 0;
    for (const t of this.tasks.values()) {
      total++;
      totalBytes += t.size || 0;
      sentBytes += Math.min(t.size || 0, t.uploadedBytes || 0);
      if (t.status === 'done') done++;
      else if (t.status === 'dup') dup++;
      else if (t.status === 'err') err++;
      else if (t.status === 'needs_reselect') reselect++;
    }

    const finished = done + dup + err;
    const pct = totalBytes > 0
      ? Math.min(100, Math.round((sentBytes / totalBytes) * 100))
      : (total > 0 ? Math.round((finished / total) * 100) : 0);
    if (this.fillEl) this.fillEl.style.width = `${pct}%`;

    const elapsedSec = Math.max(0.3, (performance.now() - this.startTime) / 1000);
    const speed = formatBytes(this.bytesThisRun / elapsedSec);

    if (this.retryBtn) {
      this.retryBtn.classList.toggle('hidden', err === 0);
    }

    if (this.active > 0 || this.queue.length > 0) {
      const prefix = this.paused ? '已暂停' : '上传中';
      this.summaryEl.textContent = `${prefix} ${finished}/${total} (${pct}%) · ${speed}/s`;
    } else if (reselect > 0) {
      this.summaryEl.textContent = `发现 ${reselect} 个断点可续传 · 已完成 ${done + dup}`;
    } else if (total > 0) {
      const parts = [`入库 ${done} 张`];
      if (dup > 0) parts.push(`秒传 ${dup}`);
      if (err > 0) parts.push(`失败 ${err}`);
      this.summaryEl.textContent = `传输完成 · ${parts.join(' / ')}`;
    } else {
      this.summaryEl.textContent = '上传队列空闲';
    }

    this.syncFab(total, finished, pct, reselect, err);
  }

  syncFab(total = null, finished = null, pct = 0, reselect = 0, err = 0) {
    if (!this.fabBtn) return;
    if (total === null) {
      total = this.tasks.size;
      finished = 0;
      for (const t of this.tasks.values()) {
        if (['done', 'dup', 'err'].includes(t.status)) finished++;
        if (t.status === 'needs_reselect') reselect++;
        if (t.status === 'err') err++;
      }
    }
    const drawerOpen = this.drawer && !this.drawer.classList.contains('hidden');
    const shouldShowFab = !drawerOpen && (this.active > 0 || this.queue.length > 0 || reselect > 0 || err > 0);
    this.fabBtn.classList.toggle('hidden', !shouldShowFab);
    if (shouldShowFab && this.fabText) {
      if (this.active > 0 || this.queue.length > 0) {
        this.fabText.textContent = `上传 ${finished}/${total} (${pct}%)`;
      } else if (reselect > 0) {
        this.fabText.textContent = `${reselect} 个断点待续传`;
      } else {
        this.fabText.textContent = `${err} 个失败待重试`;
      }
    }
  }

  pump() {
    while (!this.paused && this.active < CONCURRENCY && this.queue.length > 0) {
      const key = this.queue.shift();
      const task = this.tasks.get(key);
      if (!task || !task.file || ['done', 'dup'].includes(task.status)) continue;

      this.active++;
      this.processTask(task).finally(() => {
        this.active--;
        this.updateSummary();
        this.schedulePersist();
        if (this.queue.length === 0 && this.active === 0) {
          this.persistManifestNow();
          if (this.sessionAdded > 0 || this.sessionDup > 0) {
            this.onCompleteBatch?.(this.sessionAdded, this.sessionDup);
            this.sessionAdded = 0;
            this.sessionDup = 0;
          }
        } else {
          this.pump();
        }
      });
    }
  }

  async processTask(task) {
    task.status = 'uploading';
    task.statusText = '连接中...';
    this.updateRowQuick(task);
    this.schedulePersist();

    try {
      let result;
      if (task.file.size <= DIRECT_LIMIT) {
        result = await this.uploadDirectWithRetry(task);
      } else {
        result = await this.uploadChunkedResumable(task);
      }

      task.uploadedBytes = task.size;
      task.file = null;
      task.uploadId = null;
      UploadIDB.del(task.key);
      this.idbBytesUsed = Math.max(0, this.idbBytesUsed - (task.size || 0));

      if (result.duplicate) {
        task.status = 'dup';
        task.statusText = '已存在(秒传)';
        this.sessionDup++;
      } else {
        task.status = 'done';
        task.statusText = '完成 ✓';
        this.sessionAdded++;
      }
      this.renderList();
    } catch (err) {
      console.error('Upload error:', err);
      task.status = 'err';
      task.statusText = `失败(${String(err.message || '网络中断').slice(0, 18)})`;
      this.renderList();
    }
  }

  async fetchWithRetry(label, task, fn) {
    let lastErr;
    for (let attempt = 0; attempt <= RETRY_DELAYS_MS.length; attempt++) {
      await this.waitIfPaused();
      await waitForOnline();
      try {
        return await fn();
      } catch (err) {
        lastErr = err;
        // Don't retry explicit 4xx client validation errors (except 408/429)
        if (err.httpStatus && err.httpStatus >= 400 && err.httpStatus < 500 && err.httpStatus !== 408 && err.httpStatus !== 429) {
          throw err;
        }
        if (attempt >= RETRY_DELAYS_MS.length) break;
        const waitMs = RETRY_DELAYS_MS[attempt];
        task.status = 'retrying';
        task.statusText = `${label}重试(${attempt + 1}/${RETRY_DELAYS_MS.length})...`;
        this.updateRowQuick(task);
        await sleep(waitMs);
      }
    }
    throw lastErr || new Error('网络异常');
  }

  async uploadDirectWithRetry(task) {
    return this.fetchWithRetry('重连', task, async () => {
      task.status = 'uploading';
      task.statusText = '上传中...';
      this.updateRowQuick(task);

      const fd = new FormData();
      fd.append('file', task.file, task.file.name);
      if (task.albumName) fd.append('album_name', task.albumName);
      if (task.lastModified) fd.append('last_modified_ms', String(task.lastModified));

      const res = await fetch('/api/upload/direct', { method: 'POST', body: fd });
      if (!res.ok) {
        const err = new Error((await res.text().catch(() => '')) || `HTTP ${res.status}`);
        err.httpStatus = res.status;
        throw err;
      }
      this.bytesThisRun += task.file.size;
      task.uploadedBytes = task.file.size;
      return res.json();
    });
  }

  async uploadChunkedResumable(task) {
    // Step 1: Init or resume existing session on server (matches filename + size + lastModified!)
    const initData = await this.fetchWithRetry('初始化', task, async () => {
      const res = await fetch('/api/upload/init', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          filename: task.file.name,
          total_size: task.file.size,
          album_name: task.albumName,
          last_modified_ms: task.lastModified || null,
        }),
      });
      if (!res.ok) {
        const err = new Error((await res.text().catch(() => '')) || `HTTP ${res.status}`);
        err.httpStatus = res.status;
        throw err;
      }
      return res.json();
    });

    if (initData.duplicate) {
      return initData;
    }

    let uploadId = initData.upload_id;
    let offset = Math.max(0, Math.min(task.file.size, initData.received_bytes || 0));
    task.uploadId = uploadId;
    task.uploadedBytes = offset;
    if (initData.resumed && offset > 0) {
      const pct = Math.round((offset / task.file.size) * 100);
      task.statusText = `从 ${pct}% 续传中...`;
      this.updateRowQuick(task);
    }
    this.schedulePersist();

    // Step 2: Stream chunks with per-chunk retry & server-side byte resync after network/server restarts
    while (offset < task.file.size) {
      await this.waitIfPaused();
      await waitForOnline();

      const end = Math.min(offset + CHUNK_SIZE, task.file.size);
      const slice = task.file.slice(offset, end);

      let chunkRes;
      let attempt = 0;
      while (true) {
        await this.waitIfPaused();
        await waitForOnline();
        try {
          task.status = 'uploading';
          const pct = Math.round((offset / task.file.size) * 100);
          task.statusText = `${pct}% (${formatBytes(offset)}/${formatBytes(task.file.size)})`;
          this.updateRowQuick(task);

          const putRes = await fetch(`/api/upload/chunk/${encodeURIComponent(uploadId)}?offset=${offset}`, {
            method: 'PUT',
            body: slice,
          });
          if (putRes.status === 404) {
            // Session was removed on server; re-init cleanly from scratch
            const err = new Error('SESSION_LOST');
            err.sessionLost = true;
            throw err;
          }
          if (!putRes.ok) {
            const err = new Error((await putRes.text().catch(() => '')) || `HTTP ${putRes.status}`);
            err.httpStatus = putRes.status;
            throw err;
          }
          chunkRes = await putRes.json();
          break;
        } catch (err) {
          if (err.sessionLost) {
            return this.uploadChunkedResumable(task);
          }
          if (attempt >= RETRY_DELAYS_MS.length) throw err;
          const waitMs = RETRY_DELAYS_MS[attempt++];
          task.status = 'retrying';
          task.statusText = `断线重连(${attempt}/${RETRY_DELAYS_MS.length})...`;
          this.updateRowQuick(task);
          await sleep(waitMs);

          // Resync exact received_bytes from server after reconnect / server restart!
          try {
            const stRes = await fetch(`/api/upload/session/${encodeURIComponent(uploadId)}`);
            if (stRes.ok) {
              const info = await stRes.json();
              if (typeof info.received_bytes === 'number' && info.received_bytes > offset) {
                offset = Math.min(task.file.size, info.received_bytes);
                task.uploadedBytes = offset;
                break;
              }
            } else if (stRes.status === 404) {
              return this.uploadChunkedResumable(task);
            }
          } catch {}
        }
      }

      if (chunkRes) {
        const written = end - offset;
        offset = Math.max(end, Math.min(task.file.size, chunkRes.received || end));
        this.bytesThisRun += written;
        task.uploadedBytes = offset;
        this.updateSummary();
        this.schedulePersist();
      }
    }

    // Step 3: Finalize & ingest into vault (with retry in case server just restarted right at 100%!)
    task.statusText = '校验入库中...';
    this.updateRowQuick(task);
    return this.fetchWithRetry('入库', task, async () => {
      const doneRes = await fetch(`/api/upload/complete/${encodeURIComponent(uploadId)}`, {
        method: 'POST',
      });
      if (!doneRes.ok) {
        const err = new Error((await doneRes.text().catch(() => '')) || `HTTP ${doneRes.status}`);
        err.httpStatus = doneRes.status;
        throw err;
      }
      return doneRes.json();
    });
  }
}
