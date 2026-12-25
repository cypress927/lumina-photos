import { api, escapeHtml, formatDuration, formatMonthLabel } from './api.js';
import { thumbHashToDataURL } from './thumbhash.js';

const MAX_HYDRATED_BUCKETS = 14;

function getTargetRowHeight() {
  return window.innerWidth <= 640 ? 124 : window.innerWidth <= 900 ? 168 : 206;
}

/**
 * Million-photo capable Bucket-Virtualized Justified Timeline Grid.
 * - Loads tiny TimeBucket[] metadata first
 * - Lazy-hydrates visible months via IntersectionObserver
 * - Evicts off-screen bucket DOM nodes when scrolling through hundreds of months
 * - Interactive right-side Year/Month Scrubber for instant jump across years
 */
export class TimelineView {
  constructor({ viewport, scrubber, onOpenLightbox, onSelectionChange }) {
    this.viewport = viewport;
    this.scrubber = scrubber;
    this.onOpenLightbox = onOpenLightbox;
    this.onSelectionChange = onSelectionChange;

    this.buckets = [];
    this.filterParams = {};
    this.bucketData = new Map(); // month -> TimelineItem[]
    this.bucketAbort = new Map(); // month -> AbortController
    this.hydratedOrder = [];
    this.selectedIds = new Set();
    this.manualSelectMode = false;
    this.lastClickedId = null;
    this.flatItems = []; // used for search/flat mode or lightbox list
    this.observer = null;
  }

  destroy() {
    if (this.observer) {
      this.observer.disconnect();
      this.observer = null;
    }
    for (const ctrl of this.bucketAbort.values()) ctrl.abort();
    this.bucketAbort.clear();
    this.scrubber.classList.add('hidden');
  }

  clearSelection() {
    this.selectedIds.clear();
    this.manualSelectMode = false;
    this.lastClickedId = null;
    this.viewport.classList.remove('selecting-mode');
    this.viewport.querySelectorAll('.photo-tile.selected').forEach((el) => el.classList.remove('selected'));
    this.onSelectionChange(this.selectedIds);
  }

  toggleManualSelectMode() {
    this.manualSelectMode = !this.manualSelectMode;
    if (!this.manualSelectMode) {
      this.selectedIds.clear();
      this.lastClickedId = null;
    }
    this.syncSelectionVisuals();
    return this.manualSelectMode;
  }

  getSelectedIds() {
    return Array.from(this.selectedIds);
  }

  async renderBuckets(filterParams = {}, headerHtml = '') {
    this.destroy();
    this.filterParams = filterParams;
    this.bucketData.clear();
    this.hydratedOrder = [];
    this.flatItems = [];

    const buckets = await api.getBuckets(filterParams);
    this.buckets = buckets;
    this.viewport.innerHTML = '';

    if (headerHtml) {
      const h = document.createElement('div');
      h.innerHTML = headerHtml;
      this.viewport.appendChild(h);
    }

    if (buckets.length === 0) {
      this.viewport.insertAdjacentHTML(
        'beforeend',
        `<div class="empty-state">
          <h2>这里还没有照片</h2>
          <p>直接把照片、视频、RAW 或整个本地文件夹拖拽到浏览器窗口即可极速入库，支持自动去重与离线检索。</p>
        </div>`
      );
      return;
    }

    const rowH = getTargetRowHeight();
    const estCols = Math.max(2, Math.floor((this.viewport.clientWidth - 24) / Math.max(110, rowH * 1.15)));
    const frag = document.createDocumentFragment();
    for (const b of buckets) {
      const sec = document.createElement('section');
      sec.className = 'month-section';
      sec.dataset.month = b.month;
      const estRows = Math.ceil(b.count / estCols);
      const estHeight = Math.max(rowH, estRows * (rowH + 4));

      sec.innerHTML = `
        <div class="month-header">
          <div>
            <span class="month-title">${escapeHtml(formatMonthLabel(b.month))}</span>
            <span class="month-count">${b.count} 项</span>
          </div>
          <button class="month-select-btn" data-select-month="${escapeHtml(b.month)}">全选本月</button>
        </div>
        <div class="justified-grid" style="min-height:${estHeight}px"></div>
      `;
      frag.appendChild(sec);
    }
    this.viewport.appendChild(frag);

    this.viewport.querySelectorAll('[data-select-month]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        const m = btn.dataset.selectMonth;
        if (!this.bucketData.has(m)) {
          await this.hydrateBucket(this.viewport.querySelector(`section[data-month="${m}"]`));
        }
        const items = this.bucketData.get(m) || [];
        const allSelected = items.length > 0 && items.every((it) => this.selectedIds.has(it.id));
        for (const it of items) {
          if (allSelected) this.selectedIds.delete(it.id);
          else this.selectedIds.add(it.id);
        }
        this.syncSelectionVisuals();
      });
    });

    this.renderScrubber(buckets);

    this.observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) {
            this.hydrateBucket(entry.target);
          }
        }
      },
      { root: this.viewport, rootMargin: '900px 0px' }
    );

    this.viewport.querySelectorAll('.month-section').forEach((sec) => this.observer.observe(sec));
  }

  renderScrubber(buckets) {
    if (buckets.length < 2) {
      this.scrubber.classList.add('hidden');
      return;
    }
    this.scrubber.innerHTML = '';
    const seenYears = new Set();
    for (const b of buckets) {
      const y = b.month.slice(0, 4);
      if (!seenYears.has(y)) {
        seenYears.add(y);
        const yEl = document.createElement('div');
        yEl.className = 'scrubber-year';
        yEl.textContent = y;
        yEl.title = `跳转到 ${b.month}`;
        yEl.addEventListener('click', () => this.scrollToMonth(b.month));
        this.scrubber.appendChild(yEl);
      } else {
        const dot = document.createElement('div');
        dot.className = 'scrubber-dot';
        dot.title = `${formatMonthLabel(b.month)} (${b.count})`;
        dot.addEventListener('click', () => this.scrollToMonth(b.month));
        this.scrubber.appendChild(dot);
      }
    }
    this.scrubber.classList.remove('hidden');
  }

  scrollToMonth(month) {
    const el = this.viewport.querySelector(`section[data-month="${month}"]`);
    if (el) el.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }

  async hydrateBucket(sectionEl) {
    if (!sectionEl) return;
    const month = sectionEl.dataset.month;
    if (sectionEl.dataset.hydrated === '1' || sectionEl.dataset.loading === '1') return;

    sectionEl.dataset.loading = '1';
    const ctrl = new AbortController();
    this.bucketAbort.set(month, ctrl);

    try {
      let items = this.bucketData.get(month);
      if (!items) {
        items = await api.getBucketItems(month, this.filterParams, ctrl.signal);
        this.bucketData.set(month, items);
      }
      const grid = sectionEl.querySelector('.justified-grid');
      grid.innerHTML = '';
      grid.style.minHeight = '';
      this.appendTilesToGrid(grid, items);
      sectionEl.dataset.hydrated = '1';
      sectionEl.dataset.loading = '0';

      this.hydratedOrder = this.hydratedOrder.filter((m) => m !== month);
      this.hydratedOrder.push(month);
      this.evictFarBuckets();
    } catch (e) {
      sectionEl.dataset.loading = '0';
      if (e.name !== 'AbortError') console.error('Bucket load failed:', e);
    } finally {
      this.bucketAbort.delete(month);
    }
  }

  evictFarBuckets() {
    while (this.hydratedOrder.length > MAX_HYDRATED_BUCKETS) {
      const oldest = this.hydratedOrder.shift();
      const sec = this.viewport.querySelector(`section[data-month="${oldest}"]`);
      if (!sec) continue;
      const rect = sec.getBoundingClientRect();
      // Only evict if far outside viewport
      if (rect.bottom < -1200 || rect.top > window.innerHeight + 1200) {
        const grid = sec.querySelector('.justified-grid');
        const h = grid.offsetHeight;
        grid.style.minHeight = `${h}px`;
        grid.innerHTML = '';
        sec.dataset.hydrated = '0';
      } else {
        this.hydratedOrder.push(oldest);
        break;
      }
    }
  }

  /** Render flat search / similarity results with optional match reason badges */
  renderFlatHits(hits, emptyMsg = '没有找到匹配的照片') {
    this.destroy();
    this.flatItems = hits.map((h) => h.item || h);
    this.viewport.innerHTML = '';

    if (hits.length === 0) {
      this.viewport.innerHTML = `<div class="empty-state"><h2>无匹配结果</h2><p>${escapeHtml(emptyMsg)}</p></div>`;
      return;
    }

    const grid = document.createElement('div');
    grid.className = 'justified-grid';
    this.appendTilesToGrid(grid, hits, true);
    this.viewport.appendChild(grid);
  }

  appendTilesToGrid(grid, entries, isHitWrapper = false) {
    const rowH = getTargetRowHeight();
    const frag = document.createDocumentFragment();
    for (const raw of entries) {
      const item = isHitWrapper ? (raw.item || raw) : raw;
      const reasons = isHitWrapper ? (raw.match_reasons || []) : [];

      const ratio = item.w > 0 && item.h > 0 ? Math.max(0.45, Math.min(2.6, item.w / item.h)) : 1.33;
      const basis = Math.round(rowH * ratio);

      const tile = document.createElement('div');
      tile.className = 'photo-tile' + (this.selectedIds.has(item.id) ? ' selected' : '');
      tile.dataset.id = String(item.id);
      tile.style.width = `${basis}px`;
      tile.style.height = `${rowH}px`;
      tile.style.flexBasis = `${basis}px`;
      tile.style.flexGrow = String(ratio);
      tile.style.maxWidth = `${Math.round(basis * 1.65)}px`;
      if (item.col) tile.style.background = item.col;

      const bgUrl = item.th ? thumbHashToDataURL(item.th) : '';
      const badgeLeft = reasons.length > 0
        ? `<span class="tile-pill">${escapeHtml(reasons[0])}</span>`
        : (item.mt === 'raw' ? `<span class="tile-pill">RAW</span>` : '');
      const badgeRight = item.mt === 'video'
        ? `<span class="tile-pill">▶ ${escapeHtml(formatDuration(item.dur) || '视频')}</span>`
        : '';

      tile.innerHTML = `
        ${bgUrl ? `<img class="thumb-bg" src="${bgUrl}" alt="" />` : ''}
        ${item.has_thumb
          ? `<img class="thumb-img" src="/api/photos/${item.id}/thumb" loading="lazy" decoding="async" alt="" />`
          : `<div style="position:absolute;inset:0;display:grid;place-items:center;color:#fff;font-size:12px;opacity:.75">${escapeHtml(item.mt.toUpperCase())}</div>`}
        <div class="tile-check">${this.selectedIds.has(item.id) ? '✓' : ''}</div>
        ${item.fav ? `<div class="tile-fav">♥</div>` : ''}
        <div class="tile-badges">${badgeLeft}${badgeRight}</div>
      `;

      const img = tile.querySelector('img.thumb-img');
      if (img) {
        img.addEventListener('load', () => img.classList.add('loaded'), { once: true });
      }

      tile.querySelector('.tile-check').addEventListener('click', (e) => {
        e.stopPropagation();
        this.toggleSelect(item.id, e.shiftKey);
      });

      // Touch long-press (450ms) enters multi-select cleanly on mobile without interfering with scroll
      let lpTimer = null;
      let lpStart = null;
      let lpTriggered = false;
      tile.addEventListener('touchstart', (e) => {
        if (e.touches.length !== 1) return;
        lpTriggered = false;
        lpStart = { x: e.touches[0].clientX, y: e.touches[0].clientY };
        lpTimer = setTimeout(() => {
          lpTriggered = true;
          this.manualSelectMode = true;
          this.toggleSelect(item.id, false);
          navigator.vibrate?.(12);
        }, 450);
      }, { passive: true });
      tile.addEventListener('touchmove', (e) => {
        if (!lpTimer || !lpStart || e.touches.length !== 1) return;
        const dx = Math.abs(e.touches[0].clientX - lpStart.x);
        const dy = Math.abs(e.touches[0].clientY - lpStart.y);
        if (dx > 10 || dy > 10) {
          clearTimeout(lpTimer);
          lpTimer = null;
        }
      }, { passive: true });
      const cancelLp = () => {
        if (lpTimer) {
          clearTimeout(lpTimer);
          lpTimer = null;
        }
      };
      tile.addEventListener('touchend', cancelLp, { passive: true });
      tile.addEventListener('touchcancel', cancelLp, { passive: true });

      tile.addEventListener('click', (e) => {
        if (lpTriggered) {
          lpTriggered = false;
          return;
        }
        if (this.manualSelectMode || this.selectedIds.size > 0 || e.ctrlKey || e.metaKey || e.shiftKey) {
          this.toggleSelect(item.id, e.shiftKey);
          return;
        }
        const allItems = this.collectCurrentList();
        const idx = allItems.findIndex((x) => x.id === item.id);
        this.onOpenLightbox(allItems, Math.max(0, idx));
      });

      frag.appendChild(tile);
    }
    // Spacer avoids ugly over-stretched last row
    const spacer = document.createElement('div');
    spacer.style.flexGrow = '10';
    spacer.style.minWidth = '1px';
    frag.appendChild(spacer);

    grid.appendChild(frag);
  }

  collectCurrentList() {
    if (this.flatItems.length > 0) return this.flatItems;
    const out = [];
    for (const b of this.buckets) {
      const items = this.bucketData.get(b.month);
      if (items) out.push(...items);
    }
    return out;
  }

  toggleSelect(id, shiftKey) {
    if (shiftKey && this.lastClickedId !== null) {
      const list = this.collectCurrentList();
      const i1 = list.findIndex((x) => x.id === this.lastClickedId);
      const i2 = list.findIndex((x) => x.id === id);
      if (i1 !== -1 && i2 !== -1) {
        const [a, b] = i1 < i2 ? [i1, i2] : [i2, i1];
        for (let i = a; i <= b; i++) this.selectedIds.add(list[i].id);
        this.lastClickedId = id;
        this.syncSelectionVisuals();
        return;
      }
    }
    if (this.selectedIds.has(id)) this.selectedIds.delete(id);
    else this.selectedIds.add(id);
    this.lastClickedId = id;
    this.syncSelectionVisuals();
  }

  syncSelectionVisuals() {
    this.viewport.classList.toggle('selecting-mode', this.manualSelectMode || this.selectedIds.size > 0);
    this.viewport.querySelectorAll('.photo-tile').forEach((tile) => {
      const id = Number(tile.dataset.id);
      const sel = this.selectedIds.has(id);
      tile.classList.toggle('selected', sel);
      const chk = tile.querySelector('.tile-check');
      if (chk) chk.textContent = sel ? '✓' : '';
    });
    this.onSelectionChange(this.selectedIds);
  }
}
