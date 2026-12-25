import { api, copyText, escapeHtml, formatBytes, formatDateTime, formatDuration, toast } from './api.js';

export class Lightbox {
  constructor({ onMutated, onFindSimilar, onFilterPerson, onFilterTag }) {
    this.onMutated = onMutated;
    this.onFindSimilar = onFindSimilar;
    this.onFilterPerson = onFilterPerson;
    this.onFilterTag = onFilterTag;

    this.items = [];
    this.index = 0;
    this.currentDetail = null;
    this.showSidebar = true;
    this.showOriginal = false;

    this.root = document.getElementById('lightbox');
    this.stage = document.getElementById('lb-stage');
    this.mediaWrap = document.getElementById('lb-media-wrap');
    this.sidebar = document.getElementById('lb-sidebar');
    this.detailsEl = document.getElementById('lb-details-content');
    this.filenameEl = document.getElementById('lb-filename');
    this.favBtn = document.getElementById('lb-fav-btn');
    this.dlBtn = document.getElementById('lb-download-btn');

    document.getElementById('lb-close-btn').addEventListener('click', () => this.close());
    document.getElementById('lb-prev-btn').addEventListener('click', () => this.step(-1));
    document.getElementById('lb-next-btn').addEventListener('click', () => this.step(1));
    document.getElementById('lb-info-btn').addEventListener('click', () => this.toggleSidebar());
    document.getElementById('lb-sheet-close-btn')?.addEventListener('click', () => this.setSidebarOpen(false));
    document.getElementById('lb-fav-btn').addEventListener('click', () => this.toggleFavorite());
    document.getElementById('lb-del-btn').addEventListener('click', () => this.deleteCurrent());
    document.getElementById('lb-similar-btn').addEventListener('click', () => {
      const cur = this.items[this.index];
      if (!cur) return;
      this.close();
      this.onFindSimilar(cur.id);
    });

    this.bindTouchGestures();

    window.addEventListener('keydown', (e) => {
      if (this.root.classList.contains('hidden')) return;
      if (['INPUT', 'TEXTAREA'].includes(document.activeElement?.tagName)) return;
      if (e.key === 'Escape') this.close();
      else if (e.key === 'ArrowLeft') this.step(-1);
      else if (e.key === 'ArrowRight') this.step(1);
      else if (e.key === 'f' || e.key === 'F') this.toggleFavorite();
      else if (e.key === 'i' || e.key === 'I') this.toggleSidebar();
      else if (e.key === 'Delete') this.deleteCurrent();
    });
  }

  bindTouchGestures() {
    let startX = 0, startY = 0, dx = 0, dy = 0, tracking = false;
    this.stage.addEventListener('touchstart', (e) => {
      if (e.touches.length !== 1) {
        tracking = false;
        return;
      }
      if (e.target.closest('button, video')) return;
      startX = e.touches[0].clientX;
      startY = e.touches[0].clientY;
      dx = 0;
      dy = 0;
      tracking = true;
      this.mediaWrap.style.transition = 'none';
    }, { passive: true });

    this.stage.addEventListener('touchmove', (e) => {
      if (!tracking || e.touches.length !== 1) return;
      dx = e.touches[0].clientX - startX;
      dy = e.touches[0].clientY - startY;
      if (Math.abs(dx) > Math.abs(dy) && Math.abs(dx) > 10) {
        this.mediaWrap.style.transform = `translate3d(${dx * 0.65}px, 0, 0)`;
      } else if (dy > 14 && dy > Math.abs(dx)) {
        this.mediaWrap.style.transform = `translate3d(0, ${dy * 0.55}px, 0)`;
      }
    }, { passive: true });

    const endGesture = () => {
      if (!tracking) return;
      tracking = false;
      this.mediaWrap.style.transition = 'transform 0.18s ease';
      this.mediaWrap.style.transform = '';
      if (Math.abs(dx) > 55 && Math.abs(dx) > Math.abs(dy) * 1.15) {
        this.step(dx < 0 ? 1 : -1);
      } else if (dy > 95 && dy > Math.abs(dx) * 1.3) {
        this.close();
      }
    };
    this.stage.addEventListener('touchend', endGesture, { passive: true });
    this.stage.addEventListener('touchcancel', endGesture, { passive: true });
  }

  open(items, index = 0) {
    if (!items || items.length === 0) return;
    this.items = items;
    this.index = Math.max(0, Math.min(index, items.length - 1));
    this.showOriginal = false;
    this.root.classList.remove('hidden');
    // On mobile/narrow viewports default info sheet closed so photo fills 100% of screen!
    this.setSidebarOpen(window.innerWidth > 820);
    this.renderCurrent();
  }

  close() {
    this.root.classList.add('hidden');
    this.mediaWrap.innerHTML = '';
    this.mediaWrap.style.transform = '';
  }

  step(delta) {
    const next = this.index + delta;
    if (next < 0 || next >= this.items.length) return;
    this.index = next;
    this.showOriginal = false;
    this.renderCurrent();
  }

  setSidebarOpen(open) {
    this.showSidebar = !!open;
    this.sidebar.classList.toggle('hidden', !this.showSidebar);
    this.sidebar.classList.toggle('sheet-open', this.showSidebar);
    this.stage.classList.toggle('no-sidebar', !this.showSidebar);
    document.getElementById('lb-info-btn')?.classList.toggle('active', this.showSidebar);
  }

  toggleSidebar() {
    this.setSidebarOpen(!this.showSidebar);
  }

  async renderCurrent() {
    const item = this.items[this.index];
    if (!item) return;

    this.filenameEl.textContent = `加载中... (${this.index + 1}/${this.items.length})`;
    this.favBtn.textContent = item.fav ? '♥' : '♡';
    this.favBtn.style.color = item.fav ? '#ff5b77' : '';
    this.dlBtn.href = `/api/photos/${item.id}/original`;

    // Render media immediately (auto-seek to exact matched timestamp for video search hits!)
    if (item.mt === 'video') {
      this.mediaWrap.innerHTML = `<video id="lb-video-el" controls autoplay playsinline src="/api/photos/${item.id}/original"></video>`;
      const vid = this.mediaWrap.querySelector('#lb-video-el');
      if (vid && item.matched_timestamp_ms != null && item.matched_timestamp_ms > 0) {
        const targetSec = item.matched_timestamp_ms / 1000;
        vid.addEventListener(
          'loadedmetadata',
          () => {
            if (targetSec < (vid.duration || Infinity)) {
              vid.currentTime = targetSec;
              toast(`已精准定位至命中画面 ${formatDuration(item.matched_timestamp_ms)}`);
            }
          },
          { once: true }
        );
      }
    } else {
      const src = this.showOriginal ? `/api/photos/${item.id}/original` : `/api/photos/${item.id}/preview`;
      this.mediaWrap.innerHTML = `<img src="${src}" alt="" />`;
    }

    // Preload adjacent N-1 and N+1 previews for zero-latency arrow stepping
    for (const off of [-1, 1]) {
      const adj = this.items[this.index + off];
      if (adj && adj.mt !== 'video') {
        const pre = new Image();
        pre.src = `/api/photos/${adj.id}/preview`;
      }
    }

    try {
      const detail = await api.getPhoto(item.id);
      if (this.items[this.index]?.id !== item.id) return;
      this.currentDetail = detail;
      this.filenameEl.textContent = `${detail.filename}  (${this.index + 1}/${this.items.length})`;
      this.favBtn.textContent = detail.is_favorite ? '♥' : '♡';
      this.favBtn.style.color = detail.is_favorite ? '#ff5b77' : '';
      this.renderDetails(detail);
    } catch (e) {
      this.detailsEl.innerHTML = `<p style="color:var(--danger)">加载详情失败: ${escapeHtml(e.message)}</p>`;
    }
  }

  renderDetails(d) {
    const exifRows = [
      ['拍摄时间', formatDateTime(d.taken_at)],
      ['分辨率', d.width && d.height ? `${d.width} × ${d.height}` : '-'],
      ['文件大小', formatBytes(d.file_size)],
      ['格式', `${d.media_type.toUpperCase()} (${d.mime_type})`],
      d.camera_model ? ['设备', [d.camera_make, d.camera_model].filter(Boolean).join(' ')] : null,
      d.lens_model ? ['镜头', d.lens_model] : null,
      d.focal_length || d.aperture || d.shutter_speed || d.iso
        ? [
            '曝光参数',
            [
              d.focal_length ? `${d.focal_length}mm` : null,
              d.aperture ? `f/${d.aperture}` : null,
              d.shutter_speed,
              d.iso ? `ISO ${d.iso}` : null,
            ]
              .filter(Boolean)
              .join(' · '),
          ]
        : null,
      d.location_name ? ['拍摄地点', d.location_name] : null,
      d.gps_lat != null && d.gps_lon != null
        ? ['GPS 坐标', `${d.gps_lat.toFixed(4)}, ${d.gps_lon.toFixed(4)}`]
        : null,
    ].filter(Boolean);

    const facesHtml =
      d.faces?.length > 0
        ? `<div class="lb-section">
            <div class="lb-section-title">识别人物 (${d.faces.length})</div>
            <div class="tag-pills">
              ${d.faces
                .map(
                  (f) => `<span class="tag-pill" style="cursor:pointer" data-person-id="${f.person_id || ''}">
                    <img src="/api/faces/${f.id}/thumb" style="width:18px;height:18px;border-radius:50%;object-fit:cover" onerror="this.style.display='none'" />
                    ${escapeHtml(f.person_name || `人物 #${f.person_id || f.id}`)}
                  </span>`
                )
                .join('')}
            </div>
          </div>`
        : '';

    const ocrHtml = d.ocr_text
      ? `<div class="lb-section">
          <div class="lb-section-title">
            <span>图内文字 (OCR)</span>
            <button class="btn btn-ghost btn-xs" id="lb-copy-ocr">复制文字</button>
          </div>
          <div class="ocr-box">${escapeHtml(d.ocr_text)}</div>
        </div>`
      : '';

    const tagsHtml = `
      <div class="lb-section">
        <div class="lb-section-title">标签</div>
        <div class="tag-pills" id="lb-tags-wrap">
          ${(d.tags || [])
            .map(
              (t) => `<span class="tag-pill">
                <span style="cursor:pointer" data-filter-tag="${escapeHtml(t)}">#${escapeHtml(t)}</span>
                <button data-del-tag="${escapeHtml(t)}" title="移除标签">×</button>
              </span>`
            )
            .join('')}
        </div>
        <div class="inline-add">
          <input id="lb-new-tag" type="text" placeholder="添加标签后回车..." />
          <button id="lb-add-tag-btn" class="btn btn-primary btn-xs">添加</button>
        </div>
      </div>`;

    const origToggleHtml =
      d.media_type !== 'video' && d.media_type !== 'raw'
        ? `<div class="lb-section">
            <button class="btn btn-ghost btn-sm" id="lb-orig-btn" style="width:100%;justify-content:center">
              ${this.showOriginal ? '切换为极速预览图' : '加载无损原图 (' + formatBytes(d.file_size) + ')'}
            </button>
          </div>`
        : '';

    const videoFramesHtml =
      d.video_frames?.length > 0
        ? `<div class="lb-section">
            <div class="lb-section-title">视频关键帧时间轴 (${d.video_frames.length} 帧 · 点击跳转)</div>
            <div class="kf-grid">
              ${d.video_frames
                .map(
                  (kf) => `<div class="kf-card" data-seek-ms="${kf.timestamp_ms}" title="点击跳转至 ${escapeHtml(formatDuration(kf.timestamp_ms))}">
                    <img src="/api/video-frames/${kf.id}/thumb" loading="lazy" alt="" />
                    <span class="kf-ts">${escapeHtml(formatDuration(kf.timestamp_ms) || '0:00')}</span>
                  </div>`
                )
                .join('')}
            </div>
          </div>`
        : '';

    this.detailsEl.innerHTML = `
      <div class="lb-section">
        <div class="lb-section-title">照片信息与 EXIF</div>
        <div class="kv-list">
          ${exifRows.map(([k, v]) => `<div class="kv-row"><span>${escapeHtml(k)}</span><span>${escapeHtml(v)}</span></div>`).join('')}
        </div>
      </div>
      ${videoFramesHtml}
      ${facesHtml}
      ${ocrHtml}
      ${tagsHtml}
      ${origToggleHtml}
    `;

    this.detailsEl.querySelectorAll('[data-seek-ms]').forEach((el) => {
      el.addEventListener('click', () => {
        const ms = Number(el.dataset.seekMs);
        const vid = this.mediaWrap.querySelector('#lb-video-el');
        if (vid) {
          vid.currentTime = ms / 1000;
          vid.play?.().catch(() => {});
          if (window.innerWidth <= 820) this.setSidebarOpen(false);
        }
      });
    });

    this.detailsEl.querySelector('#lb-copy-ocr')?.addEventListener('click', async () => {
      const ok = await copyText(d.ocr_text || '');
      toast(ok ? '已复制图内文字' : '请长按文本框手动复制');
    });

    this.detailsEl.querySelector('#lb-orig-btn')?.addEventListener('click', () => {
      this.showOriginal = !this.showOriginal;
      this.renderCurrent();
    });

    const addTag = async () => {
      const inp = this.detailsEl.querySelector('#lb-new-tag');
      const val = inp?.value.trim();
      if (!val) return;
      await api.batchAddTags([d.id], [val]);
      inp.value = '';
      this.renderCurrent();
    };
    this.detailsEl.querySelector('#lb-add-tag-btn')?.addEventListener('click', addTag);
    this.detailsEl.querySelector('#lb-new-tag')?.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') addTag();
    });

    this.detailsEl.querySelectorAll('[data-del-tag]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        await api.removeTag(d.id, btn.dataset.delTag);
        this.renderCurrent();
      });
    });

    this.detailsEl.querySelectorAll('[data-filter-tag]').forEach((el) => {
      el.addEventListener('click', () => {
        this.close();
        this.onFilterTag(el.dataset.filterTag);
      });
    });

    this.detailsEl.querySelectorAll('[data-person-id]').forEach((el) => {
      el.addEventListener('click', () => {
        const pid = Number(el.dataset.personId);
        if (pid) {
          this.close();
          this.onFilterPerson(pid);
        }
      });
    });
  }

  async toggleFavorite() {
    const item = this.items[this.index];
    if (!item) return;
    const next = !(this.currentDetail?.is_favorite ?? item.fav);
    await api.batchFavorite([item.id], next);
    item.fav = next;
    if (this.currentDetail) this.currentDetail.is_favorite = next;
    this.favBtn.textContent = next ? '♥' : '♡';
    this.favBtn.style.color = next ? '#ff5b77' : '';
    this.onMutated?.();
  }

  async deleteCurrent() {
    const item = this.items[this.index];
    if (!item) return;
    await api.batchDelete([item.id]);
    toast('已移入回收站');
    this.items.splice(this.index, 1);
    this.onMutated?.();
    if (this.items.length === 0) {
      this.close();
    } else {
      if (this.index >= this.items.length) this.index = this.items.length - 1;
      this.renderCurrent();
    }
  }
}
