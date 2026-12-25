import { api, escapeHtml, formatBytes, toast } from './api.js';
import { renderBackupView, updateBackupProgressLive } from './backup_view.js';
import { Lightbox } from './lightbox.js';
import { TimelineView } from './timeline.js';
import { UploadManager } from './uploader.js';
import {
  renderAlbumsView,
  renderDuplicatesView,
  renderMapView,
  renderPeopleView,
  renderSystemView,
} from './views.js';

class LuminaApp {
  constructor() {
    this.viewport = document.getElementById('viewport');
    this.scrubber = document.getElementById('time-scrubber');
    this.searchInput = document.getElementById('search-input');
    this.searchClearBtn = document.getElementById('search-clear-btn');
    this.suggestBox = document.getElementById('search-suggestions');
    this.filterPanel = document.getElementById('filter-panel');
    this.searchMetaBar = document.getElementById('search-meta-bar');
    this.searchChipsEl = document.getElementById('search-chips');
    this.searchStatsEl = document.getElementById('search-stats');
    this.batchBar = document.getElementById('batch-bar');

    this.currentView = 'timeline';
    this.viewContext = {};
    this.searchAbort = null;
    this.activeSearchPayload = null;

    this.timeline = new TimelineView({
      viewport: this.viewport,
      scrubber: this.scrubber,
      onOpenLightbox: (items, idx) => this.lightbox.open(items, idx),
      onSelectionChange: (sel) => this.updateBatchBar(sel),
    });

    this.lightbox = new Lightbox({
      onMutated: () => {
        this.refreshSidebarStats();
        this.reloadCurrentView();
      },
      onFindSimilar: (photoId) => this.runFindSimilar(photoId),
      onFilterPerson: (pid) => this.openPersonTimeline(pid, `人物 #${pid}`),
      onFilterTag: (tag) => {
        this.searchInput.value = `tag:${tag}`;
        this.runSearch();
      },
    });

    this.uploader = new UploadManager((added, dup) => {
      if (added > 0) {
        toast(`成功入库 ${added} 张照片${dup > 0 ? `（跳过重复 ${dup} 张）` : ''}`);
        this.refreshSidebarStats();
        if (['timeline', 'favorites', 'videos', 'albums'].includes(this.currentView)) {
          this.reloadCurrentView();
        }
      } else if (dup > 0) {
        toast(`全部 ${dup} 个文件均已存在，秒传跳过`);
      }
    });

    this.initTheme();
    this.bindNav();
    this.bindSearch();
    this.bindBatchActions();
    this.connectSSE();

    this.refreshSidebarStats();
    this.navigate('timeline');
  }

  initTheme() {
    const saved = localStorage.getItem('lumina_theme') || 'dark';
    document.documentElement.dataset.theme = saved;
    document.getElementById('theme-toggle-btn').addEventListener('click', () => {
      const next = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark';
      document.documentElement.dataset.theme = next;
      localStorage.setItem('lumina_theme', next);
    });
  }

  bindNav() {
    const sidebar = document.getElementById('sidebar');
    const backdrop = document.getElementById('sidebar-backdrop');
    const closeDrawer = () => {
      sidebar?.classList.remove('mobile-open');
      backdrop?.classList.add('hidden');
    };
    const openDrawer = () => {
      sidebar?.classList.add('mobile-open');
      backdrop?.classList.remove('hidden');
    };

    document.getElementById('mobile-menu-btn')?.addEventListener('click', openDrawer);
    document.getElementById('mb-more-btn')?.addEventListener('click', openDrawer);
    document.getElementById('sidebar-close-btn')?.addEventListener('click', closeDrawer);
    backdrop?.addEventListener('click', closeDrawer);

    document.getElementById('sidebar-uploads-btn')?.addEventListener('click', () => {
      closeDrawer();
      this.uploader.openDrawer();
    });

    const mobileSelectBtn = document.getElementById('mobile-select-btn');
    mobileSelectBtn?.addEventListener('click', () => {
      const on = this.timeline.toggleManualSelectMode();
      mobileSelectBtn.classList.toggle('active', on);
      toast(on ? '已进入多选模式：轻点照片即可勾选' : '已退出多选模式');
    });

    document.querySelectorAll('.nav-item').forEach((btn) => {
      btn.addEventListener('click', () => {
        closeDrawer();
        this.clearSearchUI(false);
        this.navigate(btn.dataset.view);
      });
    });

    document.querySelectorAll('[data-mb-view]').forEach((btn) => {
      btn.addEventListener('click', () => {
        closeDrawer();
        this.clearSearchUI(false);
        this.navigate(btn.dataset.mbView);
      });
    });

    document.getElementById('sidebar-pipeline-pill').addEventListener('click', () => {
      closeDrawer();
      this.clearSearchUI(false);
      this.navigate('system');
    });
  }

  async navigate(view, ctx = {}) {
    this.currentView = view;
    this.viewContext = ctx;
    this.timeline.clearSelection();
    document.getElementById('mobile-select-btn')?.classList.remove('active');

    document.querySelectorAll('.nav-item').forEach((b) => {
      b.classList.toggle('active', b.dataset.view === view);
    });
    document.querySelectorAll('[data-mb-view]').forEach((b) => {
      const v = b.dataset.mbView;
      const isMatch = v === view || (v === 'albums' && view === 'album') || (v === 'people' && view === 'person');
      b.classList.toggle('active', isMatch);
    });

    if (view !== 'search') {
      this.searchMetaBar.classList.add('hidden');
      this.activeSearchPayload = null;
    }

    switch (view) {
      case 'timeline':
        await this.timeline.renderBuckets({});
        break;
      case 'favorites':
        await this.timeline.renderBuckets({ favorite: true }, `<div class="view-header"><span class="view-title">♥ 收藏夹</span></div>`);
        break;
      case 'videos':
        await this.timeline.renderBuckets({ media_type: 'video' }, `<div class="view-header"><span class="view-title">▶ 视频</span></div>`);
        break;
      case 'trash':
        await this.timeline.renderBuckets(
          { trash: true },
          `<div class="view-header">
            <span class="view-title">🗑 回收站</span>
            <button class="btn btn-danger btn-sm" id="empty-trash-btn">清空回收站（永久删除）</button>
          </div>`
        );
        document.getElementById('empty-trash-btn')?.addEventListener('click', async () => {
          if (!confirm('确认彻底清空回收站？磁盘上的原始文件也会被删除且无法恢复！')) return;
          const r = await api.emptyTrash();
          toast(`已永久清理 ${r.purged} 项`);
          this.refreshSidebarStats();
          this.navigate('trash');
        });
        break;
      case 'album':
        await this.timeline.renderBuckets(
          { album_id: ctx.album.id },
          `<div class="view-header">
            <div style="display:flex;align-items:center;gap:10px">
              <button class="btn btn-ghost btn-sm" id="back-albums-btn">← 返回相册</button>
              <span class="view-title">${escapeHtml(ctx.album.name)}</span>
            </div>
          </div>`
        );
        document.getElementById('back-albums-btn')?.addEventListener('click', () => this.navigate('albums'));
        break;
      case 'person':
        await this.timeline.renderBuckets(
          { person_id: ctx.personId },
          `<div class="view-header">
            <div style="display:flex;align-items:center;gap:10px">
              <button class="btn btn-ghost btn-sm" id="back-people-btn">← 返回人物</button>
              <span class="view-title">${escapeHtml(ctx.personName)}</span>
            </div>
          </div>`
        );
        document.getElementById('back-people-btn')?.addEventListener('click', () => this.navigate('people'));
        break;
      case 'map':
        this.timeline.destroy();
        await renderMapView(this.viewport, (cluster, bbox) => {
          this.runSearch({ q: '', bbox }, `地图区域：${cluster.label || `${cluster.lat.toFixed(2)}, ${cluster.lon.toFixed(2)}`}`);
        });
        break;
      case 'people':
        this.timeline.destroy();
        await renderPeopleView(this.viewport, {
          onOpenPerson: (id, name) => this.openPersonTimeline(id, name),
          onRefresh: () => this.navigate('people'),
        });
        break;
      case 'albums':
        this.timeline.destroy();
        await renderAlbumsView(this.viewport, {
          onOpenAlbum: (album) => this.navigate('album', { album }),
          onOpenSmartAlbum: (album) => {
            this.searchInput.value = album.smart_query || '';
            this.runSearch();
          },
          onRefresh: () => {
            this.refreshSidebarStats();
            this.navigate('albums');
          },
        });
        break;
      case 'duplicates':
        this.timeline.destroy();
        await renderDuplicatesView(this.viewport, {
          onOpenLightbox: (items, idx) => this.lightbox.open(items, idx),
          onRefresh: () => this.refreshSidebarStats(),
        });
        break;
      case 'system':
        this.timeline.destroy();
        await renderSystemView(this.viewport, () => this.refreshSidebarStats());
        break;
      case 'backup':
        this.timeline.destroy();
        await renderBackupView(this.viewport, {
          openModal: (title, html, onConfirm) => this.openModal(title, html, onConfirm),
          onRefreshGlobal: () => this.refreshSidebarStats(),
        });
        break;
    }
  }

  openPersonTimeline(personId, personName) {
    this.navigate('person', { personId, personName });
  }

  reloadCurrentView() {
    if (this.currentView === 'search' && this.activeSearchPayload) {
      this.runSearch(this.activeSearchPayload);
    } else {
      this.navigate(this.currentView, this.viewContext);
    }
  }

  // ---- Omnibox Super Search ----

  bindSearch() {
    let suggestTimer = null;

    this.searchInput.addEventListener('focus', () => this.fetchSuggestions());
    this.searchInput.addEventListener('input', () => {
      this.searchClearBtn.classList.toggle('hidden', !this.searchInput.value);
      clearTimeout(suggestTimer);
      suggestTimer = setTimeout(() => this.fetchSuggestions(), 140);
    });
    this.searchInput.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        this.suggestBox.classList.add('hidden');
        this.runSearch();
      } else if (e.key === 'Escape') {
        this.suggestBox.classList.add('hidden');
        this.searchInput.blur();
      }
    });

    document.addEventListener('click', (e) => {
      if (!e.target.closest('#search-wrap')) this.suggestBox.classList.add('hidden');
    });

    // Global shortcut `/` or Ctrl+K focuses search
    window.addEventListener('keydown', (e) => {
      if (!document.getElementById('lightbox').classList.contains('hidden')) return;
      if ((e.key === '/' && !['INPUT', 'TEXTAREA', 'SELECT'].includes(document.activeElement?.tagName)) || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k')) {
        e.preventDefault();
        this.searchInput.focus();
        this.searchInput.select();
      }
    });

    this.searchClearBtn.addEventListener('click', () => this.clearSearchUI(true));

    // Image-to-Image Search
    const imgSearchFile = document.getElementById('img-search-file');
    document.getElementById('img-search-btn').addEventListener('click', () => imgSearchFile.click());
    imgSearchFile.addEventListener('change', async () => {
      const f = imgSearchFile.files?.[0];
      if (!f) return;
      imgSearchFile.value = '';
      try {
        toast('正在提取图像特征并检索相似照片...');
        const res = await api.searchByImage(f);
        this.showCustomSearchHits(
          res.items,
          [{ kind: 'semantic', label: `以图搜图: ${f.name}`, raw: '' }],
          `找到 ${res.items.length} 张相似照片 · 耗时 ${res.took_ms}ms (${res.source_engine === 'clip' ? 'CLIP 语义' : '视觉感知'})`
        );
      } catch (e) {
        toast(`以图搜图失败: ${e.message}`);
      }
    });

    // Advanced Filter Panel
    const filterBtn = document.getElementById('filter-toggle-btn');
    filterBtn.addEventListener('click', () => {
      this.filterPanel.classList.toggle('hidden');
      filterBtn.classList.toggle('active', !this.filterPanel.classList.contains('hidden'));
    });
    document.getElementById('flt-apply-btn').addEventListener('click', () => this.runSearch());
    document.getElementById('flt-reset-btn').addEventListener('click', () => {
      this.resetFilterInputs();
      this.runSearch();
    });
    document.getElementById('save-smart-album-btn').addEventListener('click', async () => {
      const q = this.buildCombinedQueryString();
      if (!q) {
        toast('请先输入搜索词或设置至少一个筛选条件');
        return;
      }
      const name = prompt(`将搜索条件「${q}」保存为智能相册，请输入相册名称：`, q.slice(0, 20));
      if (!name || !name.trim()) return;
      await api.createAlbum({ name: name.trim(), is_smart: true, smart_query: q });
      toast('智能相册已保存');
      this.refreshSidebarStats();
    });
  }

  buildCombinedQueryString() {
    const parts = [this.searchInput.value.trim()].filter(Boolean);
    const df = document.getElementById('flt-date-from').value;
    const dt = document.getElementById('flt-date-to').value;
    const mt = document.getElementById('flt-media-type').value;
    const or = document.getElementById('flt-orientation').value;
    const cam = document.getElementById('flt-camera').value.trim();
    const loc = document.getElementById('flt-location').value.trim();
    const fav = document.getElementById('flt-fav').checked;
    if (df) parts.push(`after:${df}`);
    if (dt) parts.push(`before:${dt}`);
    if (mt) parts.push(`type:${mt}`);
    if (or) parts.push(`orient:${or}`);
    if (cam) parts.push(`camera:${cam}`);
    if (loc) parts.push(`loc:${loc}`);
    if (fav) parts.push('is:fav');
    return parts.join(' ').trim();
  }

  resetFilterInputs() {
    ['flt-date-from', 'flt-date-to', 'flt-media-type', 'flt-orientation', 'flt-camera', 'flt-location'].forEach((id) => {
      document.getElementById(id).value = '';
    });
    document.getElementById('flt-fav').checked = false;
  }

  clearSearchUI(goTimeline) {
    this.searchInput.value = '';
    this.searchClearBtn.classList.add('hidden');
    this.searchMetaBar.classList.add('hidden');
    this.suggestBox.classList.add('hidden');
    this.resetFilterInputs();
    if (goTimeline) this.navigate('timeline');
  }

  async fetchSuggestions() {
    try {
      const list = await api.suggest(this.searchInput.value);
      const kindMap = { person: '人物', location: '地点', tag: '标签', camera: '设备', history: '历史' };
      const rows = list
        .map(
          (s) => `<div class="suggest-item" data-suggest-q="${escapeHtml(s.query)}">
            ${s.avatar_face_id ? `<img class="suggest-avatar" src="/api/faces/${s.avatar_face_id}/thumb" />` : `<span class="suggest-kind">${kindMap[s.kind] || s.kind}</span>`}
            <span>${escapeHtml(s.label)}</span>
            ${s.count != null ? `<span class="suggest-count">${s.count} 张</span>` : ''}
          </div>`
        )
        .join('');

      this.suggestBox.innerHTML =
        rows +
        `<div class="suggest-hint">语法提示：自然语言如 <b>去年夏天北京咖啡</b> · 精确语法 <b>ocr:发票</b> · <b>camera:sony</b> · <b>type:video</b> · <b>-排除词</b></div>`;
      this.suggestBox.classList.remove('hidden');

      this.suggestBox.querySelectorAll('[data-suggest-q]').forEach((el) => {
        el.addEventListener('click', () => {
          this.searchInput.value = el.dataset.suggestQ;
          this.searchClearBtn.classList.remove('hidden');
          this.suggestBox.classList.add('hidden');
          this.runSearch();
        });
      });
    } catch {
      this.suggestBox.classList.add('hidden');
    }
  }

  async runSearch(overridePayload = null, customLabel = null) {
    const dfVal = document.getElementById('flt-date-from').value;
    const dtVal = document.getElementById('flt-date-to').value;

    const payload = overridePayload || {
      q: this.searchInput.value.trim(),
      date_from: dfVal ? new Date(`${dfVal}T00:00:00`).getTime() : null,
      date_to: dtVal ? new Date(`${dtVal}T23:59:59`).getTime() : null,
      media_type: document.getElementById('flt-media-type').value || null,
      orientation: document.getElementById('flt-orientation').value || null,
      camera: document.getElementById('flt-camera').value.trim() || null,
      location: document.getElementById('flt-location').value.trim() || null,
      favorite_only: document.getElementById('flt-fav').checked || null,
      limit: 240,
    };

    const hasAnything =
      payload.q || payload.date_from || payload.date_to || payload.media_type ||
      payload.orientation || payload.camera || payload.location || payload.favorite_only || payload.bbox;

    if (!hasAnything) {
      this.navigate('timeline');
      return;
    }

    if (this.searchAbort) this.searchAbort.abort();
    this.searchAbort = new AbortController();
    this.activeSearchPayload = payload;
    this.currentView = 'search';
    this.searchClearBtn.classList.toggle('hidden', !this.searchInput.value);

    try {
      const resp = await api.search(payload, this.searchAbort.signal);
      const chips = [...(resp.chips || [])];
      if (customLabel) chips.unshift({ kind: 'location', label: customLabel, raw: '' });
      const statsText = `找到 ${resp.total} 张 · ${resp.took_ms}ms${resp.semantic_used ? ' · 已启用 CLIP 语义融合' : ' · 中文全文+结构化极速检索'}`;
      this.showCustomSearchHits(resp.items, chips, statsText);
    } catch (e) {
      if (e.name !== 'AbortError') toast(`搜索失败: ${e.message}`);
    }
  }

  async runFindSimilar(photoId) {
    try {
      const res = await api.findSimilar(photoId, 60);
      this.showCustomSearchHits(
        res.items,
        [{ kind: 'semantic', label: `与照片 #${photoId} 相似`, raw: '' }],
        `找到 ${res.items.length} 张相似照片 · ${res.took_ms}ms (${res.source_engine === 'clip' ? 'CLIP 语义向量' : '256维视觉感知'})`
      );
    } catch (e) {
      toast(`查找相似失败: ${e.message}`);
    }
  }

  showCustomSearchHits(items, chips, statsText) {
    this.currentView = 'search';
    this.searchMetaBar.classList.remove('hidden');
    this.searchChipsEl.innerHTML = chips
      .map(
        (c, i) => `<span class="chip">${escapeHtml(c.label)}${
          c.raw ? `<button data-remove-chip="${i}" title="移除该条件">×</button>` : ''
        }</span>`
      )
      .join('') + `<button class="btn btn-ghost btn-xs" id="exit-search-btn">返回全部照片</button>`;
    this.searchStatsEl.textContent = statsText;

    this.searchChipsEl.querySelector('#exit-search-btn')?.addEventListener('click', () => this.clearSearchUI(true));
    this.searchChipsEl.querySelectorAll('[data-remove-chip]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const chip = chips[Number(btn.dataset.removeChip)];
        if (chip?.raw) {
          this.searchInput.value = this.searchInput.value.replace(chip.raw, '').replace(/\s+/g, ' ').trim();
          this.runSearch();
        }
      });
    });

    this.timeline.renderFlatHits(items, '试试换个关键词、简化条件，或在「AI 算力与模型」页加载 CLIP/OCR 模型解锁语义与图内文字搜索。');
  }

  // ---- Batch Selection Actions ----

  updateBatchBar(selectedSet) {
    const n = selectedSet.size;
    this.batchBar.classList.toggle('hidden', n === 0);
    document.getElementById('batch-count').textContent = `已选 ${n} 项`;
    const isTrash = this.currentView === 'trash';
    document.getElementById('batch-actions-normal').classList.toggle('hidden', isTrash);
    document.getElementById('batch-actions-trash').classList.toggle('hidden', !isTrash);
  }

  bindBatchActions() {
    document.getElementById('batch-clear-btn').addEventListener('click', () => this.timeline.clearSelection());

    document.getElementById('batch-fav-btn').addEventListener('click', async () => {
      const ids = this.timeline.getSelectedIds();
      await api.batchFavorite(ids, true);
      toast(`已收藏 ${ids.length} 张照片`);
      this.timeline.clearSelection();
      this.refreshSidebarStats();
      this.reloadCurrentView();
    });

    document.getElementById('batch-album-btn').addEventListener('click', async () => {
      const ids = this.timeline.getSelectedIds();
      const albums = (await api.listAlbums()).filter((a) => !a.is_smart);
      this.openModal(
        `加入相册 (${ids.length} 张)`,
        `<div class="modal-field">
          <label>选择已有相册</label>
          <select id="m-album-select">
            <option value="">-- 或在下方输入新建相册名 --</option>
            ${albums.map((a) => `<option value="${a.id}">${escapeHtml(a.name)}</option>`).join('')}
          </select>
        </div>
        <div class="modal-field">
          <label>或新建相册</label>
          <input id="m-album-new" type="text" placeholder="新相册名称" />
        </div>`,
        async () => {
          let aid = Number(document.getElementById('m-album-select').value);
          const newName = document.getElementById('m-album-new').value.trim();
          if (!aid && newName) {
            const r = await api.createAlbum({ name: newName, is_smart: false, photo_ids: ids });
            aid = r.id;
          } else if (aid) {
            await api.addAlbumPhotos(aid, ids);
          } else {
            return;
          }
          toast('已加入相册');
          this.timeline.clearSelection();
          this.refreshSidebarStats();
        }
      );
    });

    document.getElementById('batch-tag-btn').addEventListener('click', () => {
      const ids = this.timeline.getSelectedIds();
      this.openModal(
        `批量打标签 (${ids.length} 张)`,
        `<div class="modal-field">
          <label>标签（多个用空格或逗号分隔）</label>
          <input id="m-tags-input" type="text" placeholder="如：旅行 美食 猫咪" />
        </div>`,
        async () => {
          const raw = document.getElementById('m-tags-input').value;
          const tags = raw.split(/[\s,，]+/).map((s) => s.trim()).filter(Boolean);
          if (!tags.length) return;
          await api.batchAddTags(ids, tags);
          toast(`已为 ${ids.length} 张照片添加标签`);
          this.timeline.clearSelection();
        }
      );
    });

    document.getElementById('batch-meta-btn').addEventListener('click', () => {
      const ids = this.timeline.getSelectedIds();
      this.openModal(
        `批量修正时间 / 地点 (${ids.length} 张)`,
        `<div class="modal-field">
          <label>修改拍摄时间（留空则不改）</label>
          <input id="m-taken-at" type="datetime-local" />
        </div>
        <div class="modal-field">
          <label>GPS 纬度 / 经度（可选，例如北京：39.9042, 116.4074）</label>
          <input id="m-gps" type="text" placeholder="lat, lon" />
        </div>`,
        async () => {
          const dtVal = document.getElementById('m-taken-at').value;
          const gpsVal = document.getElementById('m-gps').value.trim();
          const payload = { ids };
          if (dtVal) payload.taken_at = new Date(dtVal).getTime();
          if (gpsVal) {
            const [lat, lon] = gpsVal.split(/[,\s]+/).map(Number);
            if (!Number.isNaN(lat) && !Number.isNaN(lon)) {
              payload.gps_lat = lat;
              payload.gps_lon = lon;
            }
          }
          await api.batchMetadata(payload);
          toast('元数据已更新并同步全文索引');
          this.timeline.clearSelection();
          this.reloadCurrentView();
        }
      );
    });

    document.getElementById('batch-zip-btn').addEventListener('click', async () => {
      const ids = this.timeline.getSelectedIds();
      toast(`正在打包 ${ids.length} 张原图...`);
      await api.downloadZip(ids);
    });

    document.getElementById('batch-del-btn').addEventListener('click', async () => {
      const ids = this.timeline.getSelectedIds();
      await api.batchDelete(ids);
      toast(`已将 ${ids.length} 项移入回收站`);
      this.timeline.clearSelection();
      this.refreshSidebarStats();
      this.reloadCurrentView();
    });

    document.getElementById('batch-restore-btn').addEventListener('click', async () => {
      const ids = this.timeline.getSelectedIds();
      await api.batchRestore(ids);
      toast(`已恢复 ${ids.length} 张照片`);
      this.timeline.clearSelection();
      this.refreshSidebarStats();
      this.reloadCurrentView();
    });

    document.getElementById('batch-purge-btn').addEventListener('click', async () => {
      const ids = this.timeline.getSelectedIds();
      if (!confirm(`确认永久删除选中的 ${ids.length} 项？原图文件也将从磁盘删除！`)) return;
      await api.batchPermanentDelete(ids);
      toast(`已永久删除 ${ids.length} 项`);
      this.timeline.clearSelection();
      this.refreshSidebarStats();
      this.reloadCurrentView();
    });
  }

  openModal(title, bodyHtml, onConfirm) {
    const bd = document.getElementById('modal-backdrop');
    const dlg = document.getElementById('modal-dialog');
    dlg.innerHTML = `
      <h3>${escapeHtml(title)}</h3>
      <div>${bodyHtml}</div>
      <div class="modal-footer">
        <button class="btn btn-ghost btn-sm" id="modal-cancel">取消</button>
        <button class="btn btn-primary btn-sm" id="modal-ok">确认</button>
      </div>
    `;
    bd.classList.remove('hidden');
    const close = () => bd.classList.add('hidden');
    dlg.querySelector('#modal-cancel').addEventListener('click', close);
    dlg.querySelector('#modal-ok').addEventListener('click', async () => {
      await onConfirm();
      close();
    });
  }

  // ---- Real-Time Telemetry & Sidebar Stats ----

  async refreshSidebarStats() {
    try {
      const st = await api.getSystemStatus();
      document.getElementById('badge-all').textContent = st.stats.total_photos;
      document.getElementById('badge-fav').textContent = st.stats.total_favorites;
      document.getElementById('badge-videos').textContent = st.stats.total_videos;
      document.getElementById('badge-people').textContent = st.stats.total_people;
      document.getElementById('badge-albums').textContent = st.stats.total_albums;
      document.getElementById('badge-trash').textContent = st.stats.total_trash;
      document.getElementById('sidebar-bytes').textContent = formatBytes(
        st.storage.originals_bytes + st.storage.packs_bytes + st.storage.vectors_bytes
      );
      this.updatePipelineMini(st.pipeline);
    } catch {}
  }

  updatePipelineMini(p) {
    const dot = document.getElementById('ai-status-dot');
    const pillDot = document.querySelector('#sidebar-pipeline-pill .pulse-dot');
    const txt = document.getElementById('sidebar-pipeline-text');
    const busy = p.pending_jobs > 0 || p.active_workers > 0;
    dot.classList.toggle('busy', busy);
    pillDot.classList.toggle('busy', busy);
    if (p.mode === 'paused') {
      txt.textContent = `索引已暂停 (${p.pending_jobs} 待处理)`;
    } else if (busy) {
      txt.textContent = `AI 索引中 · 余 ${p.pending_jobs} (${p.rate_per_sec}/s)`;
    } else {
      txt.textContent = '索引就绪 · 空闲';
    }
  }

  connectSSE() {
    const es = new EventSource('/api/events');
    es.addEventListener('pipeline', (e) => {
      try {
        this.updatePipelineMini(JSON.parse(e.data));
      } catch {}
    });
    es.addEventListener('photo_added', () => {
      this.refreshSidebarStats();
    });
    es.addEventListener('backup', (e) => {
      try {
        const prog = JSON.parse(e.data);
        updateBackupProgressLive(prog, () => {
          this.refreshSidebarStats();
          if (this.currentView === 'backup') {
            this.navigate('backup');
          }
        });
      } catch {}
    });
  }
}

window.addEventListener('DOMContentLoaded', () => {
  window.__lumina = new LuminaApp();
});
