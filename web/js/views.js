import { api, copyText, escapeHtml, formatBytes, toast } from './api.js';

// ---- Map View (100% Offline Interactive Canvas Map + Optional OSM Tiles) ----

export async function renderMapView(viewport, onSelectCluster) {
  viewport.innerHTML = `
    <div class="map-shell">
      <div class="view-header" style="margin-bottom:0">
        <div>
          <span class="view-title">地图足迹</span>
          <span style="color:var(--text-muted);font-size:12.5px;margin-left:8px">滚轮缩放 / 拖拽平移 / 点击聚合气泡查看该区域照片</span>
        </div>
        <div class="map-toolbar">
          <button class="btn btn-ghost btn-sm" id="map-china-btn">聚焦中国</button>
          <button class="btn btn-ghost btn-sm" id="map-world-btn">全球视图</button>
          <button class="btn btn-ghost btn-sm" id="map-zoom-in">+</button>
          <button class="btn btn-ghost btn-sm" id="map-zoom-out">-</button>
        </div>
      </div>
      <div class="map-canvas-wrap" id="map-wrap">
        <canvas id="map-canvas"></canvas>
      </div>
    </div>
  `;

  const wrap = document.getElementById('map-wrap');
  const canvas = document.getElementById('map-canvas');
  const ctx = canvas.getContext('2d');

  // Camera state: center lon/lat and zoom level (1..14)
  let centerLon = 108.0;
  let centerLat = 33.5;
  let zoom = 3.2;
  let clusters = [];
  let dragging = false;
  let dragStart = null;

  const project = (lat, lon) => {
    const w = canvas.width;
    const h = canvas.height;
    const scale = Math.pow(2, zoom) * (w / 360) * 0.48;
    const x = w / 2 + (lon - centerLon) * scale;
    const y = h / 2 - (lat - centerLat) * scale * 1.18;
    return [x, y];
  };

  const unproject = (x, y) => {
    const w = canvas.width;
    const h = canvas.height;
    const scale = Math.pow(2, zoom) * (w / 360) * 0.48;
    const lon = centerLon + (x - w / 2) / scale;
    const lat = centerLat - (y - h / 2) / (scale * 1.18);
    return [lat, lon];
  };

  const resize = () => {
    const dpr = window.devicePixelRatio || 1;
    canvas.width = Math.max(300, Math.floor(wrap.clientWidth * dpr));
    canvas.height = Math.max(300, Math.floor(wrap.clientHeight * dpr));
    draw();
  };

  const loadClusters = async () => {
    const [topLat, leftLon] = unproject(0, 0);
    const [botLat, rightLon] = unproject(canvas.width, canvas.height);
    const bbox = [
      Math.max(-90, botLat),
      Math.max(-180, leftLon),
      Math.min(90, topLat),
      Math.min(180, rightLon),
    ];
    try {
      clusters = await api.getMapClusters(Math.round(zoom), bbox);
    } catch {
      clusters = [];
    }
    draw();
  };

  const draw = () => {
    const w = canvas.width;
    const h = canvas.height;
    const dpr = window.devicePixelRatio || 1;
    ctx.clearRect(0, 0, w, h);

    // Deep night ocean gradient
    const bg = ctx.createLinearGradient(0, 0, 0, h);
    bg.addColorStop(0, '#0c1422');
    bg.addColorStop(1, '#101d31');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, w, h);

    // Offline lat/lon graticule grid
    const step = zoom < 3 ? 30 : zoom < 6 ? 10 : zoom < 9 ? 2 : 0.5;
    ctx.strokeStyle = 'rgba(139, 168, 214, 0.10)';
    ctx.lineWidth = 1;
    ctx.font = `${11 * dpr}px sans-serif`;
    ctx.fillStyle = 'rgba(139, 168, 214, 0.35)';

    for (let lon = -180; lon <= 180; lon += step) {
      const [x] = project(0, lon);
      if (x < -20 || x > w + 20) continue;
      ctx.beginPath();
      ctx.moveTo(x, 0);
      ctx.lineTo(x, h);
      ctx.stroke();
      ctx.fillText(`${lon}°`, x + 4 * dpr, h - 8 * dpr);
    }
    for (let lat = -60; lat <= 80; lat += step) {
      const [, y] = project(lat, 0);
      if (y < -20 || y > h + 20) continue;
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(w, y);
      ctx.stroke();
      ctx.fillText(`${lat}°`, 6 * dpr, y - 4 * dpr);
    }

    // Simplified offline reference landmarks so map always has spatial orientation without internet
    const refs = [
      ['北京', 39.9, 116.4], ['上海', 31.2, 121.5], ['广州', 23.1, 113.3], ['成都', 30.6, 104.1],
      ['西安', 34.3, 108.9], ['哈尔滨', 45.8, 126.5], ['拉萨', 29.6, 91.1], ['乌鲁木齐', 43.8, 87.6],
      ['三亚', 18.2, 109.5], ['台北', 25.0, 121.5], ['东京', 35.7, 139.7], ['首尔', 37.6, 127.0],
      ['新加坡', 1.35, 103.8], ['曼谷', 13.8, 100.5], ['伦敦', 51.5, -0.1], ['巴黎', 48.9, 2.35],
      ['纽约', 40.7, -74.0], ['旧金山', 37.8, -122.4], ['悉尼', -33.9, 151.2],
    ];
    ctx.fillStyle = 'rgba(180, 200, 230, 0.35)';
    ctx.font = `${11 * dpr}px sans-serif`;
    for (const [name, lat, lon] of refs) {
      const [x, y] = project(lat, lon);
      if (x < 0 || x > w || y < 0 || y > h) continue;
      ctx.beginPath();
      ctx.arc(x, y, 2.2 * dpr, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillText(name, x + 5 * dpr, y + 3 * dpr);
    }

    // Draw Photo Cluster Bubbles
    for (const c of clusters) {
      const [x, y] = project(c.lat, c.lon);
      const r = (14 + Math.min(20, Math.log2(c.count + 1) * 4.2)) * dpr;

      // Outer glow
      ctx.beginPath();
      ctx.arc(x, y, r + 6 * dpr, 0, Math.PI * 2);
      ctx.fillStyle = 'rgba(79, 140, 255, 0.22)';
      ctx.fill();

      // Core bubble
      ctx.beginPath();
      ctx.arc(x, y, r, 0, Math.PI * 2);
      ctx.fillStyle = '#4f8cff';
      ctx.fill();
      ctx.lineWidth = 2 * dpr;
      ctx.strokeStyle = '#ffffff';
      ctx.stroke();

      // Count text
      ctx.fillStyle = '#ffffff';
      ctx.font = `bold ${12 * dpr}px sans-serif`;
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillText(String(c.count), x, y);

      if (c.label) {
        ctx.font = `${11 * dpr}px sans-serif`;
        ctx.fillStyle = '#e5edff';
        ctx.fillText(c.label, x, y + r + 11 * dpr);
      }
      ctx.textAlign = 'start';
      ctx.textBaseline = 'alphabetic';
    }

    if (clusters.length === 0) {
      ctx.fillStyle = 'rgba(200, 212, 230, 0.65)';
      ctx.font = `${14 * dpr}px sans-serif`;
      ctx.textAlign = 'center';
      ctx.fillText('当前视口暂无带 GPS 信息的照片（上传含 EXIF 定位的照片或批量补充地点后即可点亮足迹）', w / 2, h / 2);
      ctx.textAlign = 'start';
    }
  };

  let loadTimer = null;
  const scheduleLoad = () => {
    clearTimeout(loadTimer);
    loadTimer = setTimeout(loadClusters, 150);
  };

  canvas.addEventListener('wheel', (e) => {
    e.preventDefault();
    const factor = e.deltaY < 0 ? 0.55 : -0.55;
    zoom = Math.max(1.2, Math.min(13, zoom + factor));
    draw();
    scheduleLoad();
  });

  canvas.addEventListener('mousedown', (e) => {
    dragging = true;
    dragStart = { x: e.clientX, y: e.clientY, lon: centerLon, lat: centerLat, moved: false };
  });
  const onMove = (e) => {
    if (!document.body.contains(canvas)) {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
      return;
    }
    if (!dragging || !dragStart) return;
    const dx = e.clientX - dragStart.x;
    const dy = e.clientY - dragStart.y;
    if (Math.abs(dx) + Math.abs(dy) > 4) dragStart.moved = true;
    const dpr = window.devicePixelRatio || 1;
    const scale = Math.pow(2, zoom) * (canvas.width / 360) * 0.48;
    centerLon = Math.max(-180, Math.min(180, dragStart.lon - (dx * dpr) / scale));
    centerLat = Math.max(-80, Math.min(80, dragStart.lat + (dy * dpr) / (scale * 1.18)));
    draw();
  };
  const onUp = () => {
    if (dragging) {
      dragging = false;
      scheduleLoad();
    }
  };
  window.addEventListener('mousemove', onMove);
  window.addEventListener('mouseup', onUp);

  canvas.addEventListener('click', (e) => {
    if (dragStart?.moved) return;
    const rect = canvas.getBoundingClientRect();
    const dpr = window.devicePixelRatio || 1;
    const mx = (e.clientX - rect.left) * dpr;
    const my = (e.clientY - rect.top) * dpr;
    for (const c of clusters) {
      const [x, y] = project(c.lat, c.lon);
      if (Math.hypot(mx - x, my - y) <= 28 * dpr) {
        const span = Math.max(0.15, 8.0 / Math.pow(2, zoom - 1));
        onSelectCluster(c, [c.lat - span, c.lon - span, c.lat + span, c.lon + span]);
        return;
      }
    }
  });

  // Mobile touch support: 1-finger pan, 2-finger pinch zoom, tap cluster bubble
  let touchPan = null;
  let pinchStartDist = 0;
  let pinchStartZoom = zoom;
  canvas.addEventListener('touchstart', (e) => {
    if (e.touches.length === 1) {
      touchPan = { x: e.touches[0].clientX, y: e.touches[0].clientY, lon: centerLon, lat: centerLat, moved: false };
    } else if (e.touches.length === 2) {
      touchPan = null;
      pinchStartDist = Math.hypot(
        e.touches[0].clientX - e.touches[1].clientX,
        e.touches[0].clientY - e.touches[1].clientY
      );
      pinchStartZoom = zoom;
    }
  }, { passive: true });
  canvas.addEventListener('touchmove', (e) => {
    e.preventDefault();
    if (e.touches.length === 1 && touchPan) {
      const dx = e.touches[0].clientX - touchPan.x;
      const dy = e.touches[0].clientY - touchPan.y;
      if (Math.abs(dx) + Math.abs(dy) > 5) touchPan.moved = true;
      const dpr = window.devicePixelRatio || 1;
      const scale = Math.pow(2, zoom) * (canvas.width / 360) * 0.48;
      centerLon = Math.max(-180, Math.min(180, touchPan.lon - (dx * dpr) / scale));
      centerLat = Math.max(-80, Math.min(80, touchPan.lat + (dy * dpr) / (scale * 1.18)));
      draw();
    } else if (e.touches.length === 2 && pinchStartDist > 0) {
      const dist = Math.hypot(
        e.touches[0].clientX - e.touches[1].clientX,
        e.touches[0].clientY - e.touches[1].clientY
      );
      zoom = Math.max(1.2, Math.min(13, pinchStartZoom + Math.log2(dist / pinchStartDist) * 1.4));
      draw();
    }
  }, { passive: false });
  canvas.addEventListener('touchend', () => {
    if (touchPan?.moved || pinchStartDist > 0) scheduleLoad();
    touchPan = null;
    pinchStartDist = 0;
  }, { passive: true });

  document.getElementById('map-china-btn').addEventListener('click', () => {
    centerLon = 105; centerLat = 34; zoom = 3.6; draw(); loadClusters();
  });
  document.getElementById('map-world-btn').addEventListener('click', () => {
    centerLon = 20; centerLat = 20; zoom = 1.6; draw(); loadClusters();
  });
  document.getElementById('map-zoom-in').addEventListener('click', () => {
    zoom = Math.min(13, zoom + 1); draw(); loadClusters();
  });
  document.getElementById('map-zoom-out').addEventListener('click', () => {
    zoom = Math.max(1.2, zoom - 1); draw(); loadClusters();
  });

  resize();
  await loadClusters();
}

// ---- People View ----

export async function renderPeopleView(viewport, { onOpenPerson, onRefresh }) {
  const people = await api.listPeople();
  viewport.innerHTML = `
    <div class="view-header">
      <div>
        <span class="view-title">人物聚类 (${people.length})</span>
        <span style="color:var(--text-muted);font-size:12.5px;margin-left:8px">点击人物查看全部照片，支持重命名与合并同一人物</span>
      </div>
      ${people.length >= 2 ? `<button class="btn btn-ghost btn-sm" id="merge-people-btn">合并重复人物</button>` : ''}
    </div>
    ${
      people.length === 0
        ? `<div class="empty-state">
            <h2>尚未聚类出人物</h2>
            <p>将 InsightFace ONNX 模型 (<code>det.onnx</code>, <code>rec.onnx</code>) 与 <code>onnxruntime.dll</code> 放入 <code>models/face/</code> 并在「AI 算力与模型」页重载后，后台会自动完成本地人脸聚类。</p>
          </div>`
        : `<div class="card-grid">
            ${people
              .map(
                (p) => `<div class="card person-card" data-person-id="${p.id}">
                  <img class="person-avatar" src="${p.cover_face_id ? `/api/faces/${p.cover_face_id}/thumb` : ''}" alt="" />
                  <div class="card-title">${escapeHtml(p.name || `未命名人物 #${p.id}`)}</div>
                  <div class="card-sub" style="justify-content:center;gap:8px;margin-top:6px">
                    <span>${p.photo_count} 张照片</span>
                    <button class="btn btn-ghost btn-xs" data-rename-person="${p.id}" data-cur-name="${escapeHtml(p.name || '')}">改名</button>
                  </div>
                </div>`
              )
              .join('')}
          </div>`
    }
  `;

  viewport.querySelectorAll('.person-card').forEach((card) => {
    card.addEventListener('click', (e) => {
      if (e.target.closest('[data-rename-person]')) return;
      const pid = Number(card.dataset.personId);
      const p = people.find((x) => x.id === pid);
      onOpenPerson(pid, p?.name || `人物 #${pid}`);
    });
  });

  viewport.querySelectorAll('[data-rename-person]').forEach((btn) => {
    btn.addEventListener('click', async (e) => {
      e.stopPropagation();
      const pid = Number(btn.dataset.renamePerson);
      const next = prompt('请输入人物名称：', btn.dataset.curName || '');
      if (next === null) return;
      await api.renamePerson(pid, next);
      toast('已更新人物名称');
      onRefresh();
    });
  });

  document.getElementById('merge-people-btn')?.addEventListener('click', async () => {
    const src = prompt('输入要被合并的源人物 ID（合并后归入目标人物）：');
    if (!src) return;
    const dst = prompt('输入目标保留的人物 ID：');
    if (!dst) return;
    await api.mergePeople(Number(src), Number(dst));
    toast('人物合并成功');
    onRefresh();
  });
}

// ---- Albums & Smart Albums View ----

export async function renderAlbumsView(viewport, { onOpenAlbum, onOpenSmartAlbum, onRefresh }) {
  const albums = await api.listAlbums();
  viewport.innerHTML = `
    <div class="view-header">
      <span class="view-title">相册与智能相册 (${albums.length})</span>
      <button class="btn btn-primary btn-sm" id="new-album-btn">+ 新建手动相册</button>
    </div>
    ${
      albums.length === 0
        ? `<div class="empty-state">
            <h2>还没有相册</h2>
            <p>你可以手动创建相册、拖拽本地文件夹自动按文件夹名建相册，或者在搜索框筛选后点击「保存为智能相册」。</p>
          </div>`
        : `<div class="card-grid">
            ${albums
              .map(
                (a) => `<div class="card album-card" data-album-id="${a.id}">
                  <div class="card-cover">
                    ${
                      a.cover_photo_id
                        ? `<img src="/api/photos/${a.cover_photo_id}/thumb" loading="lazy" alt="" />`
                        : `<span style="font-size:28px">${a.is_smart ? '✦' : '▤'}</span>`
                    }
                  </div>
                  <div class="card-body">
                    <div class="card-title">${a.is_smart ? '✦ ' : ''}${escapeHtml(a.name)}</div>
                    <div class="card-sub">
                      <span>${a.is_smart ? `规则: ${escapeHtml(a.smart_query || '')}` : `${a.photo_count} 张照片`}</span>
                      <button class="icon-btn" data-del-album="${a.id}" title="删除相册">🗑</button>
                    </div>
                  </div>
                </div>`
              )
              .join('')}
          </div>`
    }
  `;

  document.getElementById('new-album-btn').addEventListener('click', async () => {
    const name = prompt('请输入新相册名称：');
    if (!name || !name.trim()) return;
    await api.createAlbum({ name: name.trim(), is_smart: false });
    toast('相册已创建');
    onRefresh();
  });

  viewport.querySelectorAll('.album-card').forEach((card) => {
    card.addEventListener('click', (e) => {
      if (e.target.closest('[data-del-album]')) return;
      const a = albums.find((x) => x.id === Number(card.dataset.albumId));
      if (!a) return;
      if (a.is_smart) onOpenSmartAlbum(a);
      else onOpenAlbum(a);
    });
  });

  viewport.querySelectorAll('[data-del-album]').forEach((btn) => {
    btn.addEventListener('click', async (e) => {
      e.stopPropagation();
      if (!confirm('确认删除该相册？（不会删除里面的原图照片）')) return;
      await api.deleteAlbum(Number(btn.dataset.delAlbum));
      toast('相册已删除');
      onRefresh();
    });
  });
}

// ---- Duplicates / Burst Cleanup View ----

export async function renderDuplicatesView(viewport, { onOpenLightbox, onRefresh }) {
  let threshold = 0.93;

  const render = async () => {
    viewport.innerHTML = `<div class="view-header"><span class="view-title">正在扫描相似与连拍照片...</span></div>`;
    const groups = await api.findDuplicates(threshold);

    viewport.innerHTML = `
      <div class="view-header">
        <div>
          <span class="view-title">相似与连拍清理 (${groups.length} 组)</span>
          <span style="color:var(--text-muted);font-size:12.5px;margin-left:8px">基于 256 维纯 Rust 视觉感知向量实时聚类，零额外算力</span>
        </div>
        <div style="display:flex;align-items:center;gap:10px;font-size:12.5px">
          <label>相似度阈值: <strong id="dup-val">${Math.round(threshold * 100)}%</strong></label>
          <input id="dup-slider" type="range" min="0.85" max="0.99" step="0.01" value="${threshold}" />
        </div>
      </div>
      ${
        groups.length === 0
          ? `<div class="empty-state"><h2>没有发现近似重复或连拍组</h2><p>可以尝试略微调低右上角相似度阈值来查找构图近似的照片。</p></div>`
          : groups
              .map(
                (g, gi) => `<div class="dup-group">
                  <div class="dup-group-head">
                    <span>相似组 #${gi + 1} · 共 ${g.items.length} 张</span>
                    <button class="btn btn-danger btn-xs" data-keep-first="${gi}">保留第 1 张，其余 ${g.items.length - 1} 张移入回收站</button>
                  </div>
                  <div class="dup-row">
                    ${g.items
                      .map(
                        (it, ii) => `<div class="dup-item">
                          <img src="/api/photos/${it.id}/thumb" data-open-dup="${gi}:${ii}" alt="" />
                          <div class="dup-item-meta">
                            <span>${it.w}×${it.h}</span>
                            <button class="icon-btn" data-del-one="${it.id}" title="移入回收站">🗑</button>
                          </div>
                        </div>`
                      )
                      .join('')}
                  </div>
                </div>`
              )
              .join('')
      }
    `;

    const slider = document.getElementById('dup-slider');
    slider?.addEventListener('change', () => {
      threshold = parseFloat(slider.value);
      render();
    });

    viewport.querySelectorAll('[data-open-dup]').forEach((img) => {
      img.addEventListener('click', () => {
        const [gi, ii] = img.dataset.openDup.split(':').map(Number);
        onOpenLightbox(groups[gi].items, ii);
      });
    });

    viewport.querySelectorAll('[data-keep-first]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        const gi = Number(btn.dataset.keepFirst);
        const delIds = groups[gi].items.slice(1).map((x) => x.id);
        await api.batchDelete(delIds);
        toast(`已将 ${delIds.length} 张重复照片移入回收站`);
        onRefresh();
        render();
      });
    });

    viewport.querySelectorAll('[data-del-one]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        await api.batchDelete([Number(btn.dataset.delOne)]);
        toast('已移入回收站');
        onRefresh();
        render();
      });
    });
  };

  await render();
}

// ---- AI Pipeline, Throttle & Portable Models Control Center ----

let lastAutotuneReport = null;

export async function renderSystemView(viewport, onRefreshGlobal) {
  const status = await api.getSystemStatus();
  const { stats, pipeline, models, storage, hardware, perf, network } = status;

  const modes = [
    { id: 'silent', title: '静默模式', desc: '单线程低频，完全不卡日常使用' },
    { id: 'balanced', title: '均衡模式', desc: '适度并发，后台平稳推进索引' },
    { id: 'turbo', title: '满速模式', desc: '全力压榨 CPU/核显，快速吃掉积压' },
    { id: 'paused', title: '暂停索引', desc: '挂起后台 AI 队列，零 CPU 占用' },
  ];

  const sourceMap = {
    autotuned: { label: '本机实测最优', cls: 'ok' },
    manual: { label: '手动微调', cls: 'accent' },
    heuristic: { label: '安全默认配置', cls: 'off' },
  };
  const srcMeta = sourceMap[perf?.source] || sourceMap.heuristic;
  const ramGb = hardware ? (hardware.total_ram_mb / 1024).toFixed(1) : '-';
  const gpuText = hardware?.gpus?.length ? hardware.gpus.join(' / ') : '未检测到独立/核显 GPU';
  const showReport =
    lastAutotuneReport &&
    hardware &&
    lastAutotuneReport.hardware?.machine_id === hardware.machine_id;

  viewport.innerHTML = `
    <div class="view-header">
      <span class="view-title">AI 算力调度与本地模型中心</span>
      <div style="display:flex;gap:8px;flex-wrap:wrap">
        <button class="btn btn-primary btn-sm" id="sys-reload-models">↻ 重新扫描 models 目录</button>
        <button class="btn btn-ghost btn-sm" id="sys-reindex-ai">补全缺失 AI 索引</button>
        <button class="btn btn-ghost btn-sm" id="sys-reindex-ft">重建中文全文索引</button>
      </div>
    </div>

    <div class="stats-grid">
      <div class="stat-card">
        <div class="stat-label">图库总量</div>
        <div class="stat-value">${stats.total_photos.toLocaleString()}</div>
        <div class="stat-sub">视频 ${stats.total_videos} · RAW ${stats.total_raws} · 收藏 ${stats.total_favorites}</div>
      </div>
      <div class="stat-card">
        <div class="stat-label">原始文件大小</div>
        <div class="stat-value">${formatBytes(storage.originals_bytes)}</div>
        <div class="stat-sub">缩略图包 ${formatBytes(storage.packs_bytes)} · 向量 ${formatBytes(storage.vectors_bytes)}</div>
      </div>
      <div class="stat-card">
        <div class="stat-label">AI 索引覆盖</div>
        <div class="stat-value">${stats.indexed_clip} / ${stats.total_photos}</div>
        <div class="stat-sub">CLIP ${stats.indexed_clip} · OCR ${stats.indexed_ocr} · 人脸 ${stats.indexed_face}</div>
      </div>
      <div class="stat-card">
        <div class="stat-label">后台队列 & 速率</div>
        <div class="stat-value">${pipeline.pending_jobs}</div>
        <div class="stat-sub">并发 ${pipeline.active_workers}/${pipeline.max_workers} · ${pipeline.rate_per_sec} 张/秒 · ${storage.cpu_cores} 线程</div>
      </div>
    </div>

    <div class="panel-box">
      <h3>
        <span>CPU / 核显后台算力档位</span>
        <span style="font-size:12px;color:var(--text-muted)">已持久化保存，重启自动生效</span>
      </h3>
      <div class="throttle-group">
        ${modes
          .map(
            (m) => `<button class="throttle-btn ${pipeline.mode === m.id ? 'active' : ''}" data-throttle="${m.id}">
              <strong>${m.title}</strong>
              <span>${m.desc}</span>
            </button>`
          )
          .join('')}
      </div>
    </div>

    ${
      network
        ? `<div class="panel-box">
      <h3>
        <span style="display:flex;align-items:center;gap:8px">
          网络与局域网访问
          <span class="status-pill ${network.allow_lan ? 'ok' : 'off'}">${
            network.allow_lan ? `局域网可访问 (${escapeHtml(network.bind_host)}:${network.port})` : `仅限本机 (${escapeHtml(network.bind_host)}:${network.port})`
          }</span>
        </span>
        <span style="font-size:12px;color:var(--text-muted)">切换后立即热生效并持久化保存</span>
      </h3>
      <div class="throttle-group">
        <button class="throttle-btn ${network.allow_lan ? 'active' : ''}" data-lan-toggle="true">
          <strong>🌐 允许局域网访问</strong>
          <span>同 Wi-Fi / 局域网内的手机、平板和电脑均可直接浏览与上传</span>
        </button>
        <button class="throttle-btn ${!network.allow_lan ? 'active' : ''}" data-lan-toggle="false">
          <strong>🔒 仅限本机访问</strong>
          <span>仅监听 127.0.0.1，拒绝来自局域网其他设备的连接</span>
        </button>
      </div>
      ${
        network.allow_lan
          ? `<div class="lan-url-box">
              <div style="font-size:12px;color:var(--text-muted);margin-bottom:6px">同局域网设备可在浏览器直接输入以下地址访问：</div>
              <div class="lan-url-list">
                ${
                  network.lan_urls?.length
                    ? network.lan_urls
                        .map(
                          (u) => `<div class="lan-url-item">
                            <code>${escapeHtml(u)}</code>
                            <button class="btn btn-ghost btn-xs" data-copy-url="${escapeHtml(u)}">复制地址</button>
                          </div>`
                        )
                        .join('')
                    : `<div class="lan-url-item"><code>http://&lt;本机局域网IP&gt;:${network.port}</code></div>`
                }
              </div>
              <div style="font-size:11.5px;color:var(--text-muted);margin-top:8px">
                提示：若手机或其他电脑无法打开，请在主机 Windows 防火墙中允许 <code>lumina.exe</code> 通过「专用网络」，或确保端口 ${network.port} 已放行。
              </div>
            </div>`
          : `<div style="font-size:12px;color:var(--text-muted);margin-top:10px">
              当前仅本机 <code>${escapeHtml(network.local_url)}</code> 可访问；需要用手机上传照片时随时点击上方「允许局域网访问」即可即时开启。
            </div>`
      }
    </div>`
        : ''
    }

    ${
      hardware && perf
        ? `<div class="panel-box">
      <h3>
        <span style="display:flex;align-items:center;gap:8px">
          本机硬件自适应与性能调优
          <span class="status-pill ${srcMeta.cls}">${srcMeta.label}</span>
        </span>
        <button class="btn btn-primary btn-sm" id="sys-autotune-btn">⚡ 一键本机性能自校准（约 15～40 秒）</button>
      </h3>

      <div class="hw-strip">
        <div><span>处理器</span><strong>${escapeHtml(hardware.cpu_name)} (${hardware.logical_cores} 线程)</strong></div>
        <div><span>系统内存</span><strong>${ramGb} GB</strong></div>
        <div><span>显卡 / DirectML</span><strong>${escapeHtml(gpuText)}${hardware.directml_dll_present ? ' · DirectML 就绪' : ' · 纯 CPU'}</strong></div>
        <div><span>本机硬件指纹</span><code>${escapeHtml(hardware.machine_id)}</code></div>
      </div>

      <div class="perf-chips">
        <div class="perf-chip">
          <span>CLIP 图像编码</span>
          <strong>${
            perf.clip_backend === 'directml'
              ? `DirectML 核显 · 固定 Batch=${perf.clip_batch_size}`
              : `CPU · ${perf.clip_workers} 实例 × ${perf.intra_threads} 线程`
          }</strong>
        </div>
        <div class="perf-chip">
          <span>OCR / 人脸并发池</span>
          <strong>CPU · ${perf.cpu_workers} 实例 × ${perf.intra_threads} 线程</strong>
        </div>
        <div class="perf-chip">
          <span>向量检索引擎</span>
          <strong>${perf.vector_threads} 线程 POPCNT</strong>
        </div>
        ${
          perf.measured_tps
            ? `<div class="perf-chip highlight"><span>本机实测吞吐</span><strong>${perf.measured_tps} 张/秒</strong></div>`
            : ''
        }
      </div>

      ${
        perf.notes
          ? `<div style="font-size:12px;color:var(--text-muted);margin-top:10px">${escapeHtml(perf.notes)}（迁移至其他电脑时，程序会按新机器指纹自动适配并独立保存配置）</div>`
          : ''
      }

      <div id="autotune-progress" style="display:none;margin-top:12px;padding:10px 12px;border-radius:8px;background:var(--accent-soft);color:var(--text);font-size:12.5px">
        ⏳ 正在当前硬件上实测多组 CPU 并发方案、固定批次核显 DirectML 混跑及 10 万级向量检索延迟，后台索引已自动暂挂，完成后立即热重载...
      </div>

      ${
        showReport
          ? `<div class="perf-report">
              <div class="perf-report-head">
                <strong>本机实测对比报告（耗时 ${lastAutotuneReport.elapsed_sec}s）</strong>
                <span>10 万向量检索：${lastAutotuneReport.vector_100k_ms} ms @ ${lastAutotuneReport.vector_threads}T</span>
              </div>
              <table class="perf-table">
                <thead>
                  <tr><th>候选配置</th><th>后端</th><th>吞吐 (张/秒)</th><th>耗时</th><th>结果</th></tr>
                </thead>
                <tbody>
                  ${lastAutotuneReport.candidates
                    .map((c) => {
                      const isWinner =
                        c.ok &&
                        c.clip_backend === perf.clip_backend &&
                        c.cpu_workers === perf.cpu_workers &&
                        c.intra_threads === perf.intra_threads &&
                        (c.clip_backend === 'directml'
                          ? c.clip_batch_size === perf.clip_batch_size
                          : c.clip_workers === perf.clip_workers);
                      return `<tr class="${isWinner ? 'winner' : ''}">
                        <td>${escapeHtml(c.label)}</td>
                        <td>${c.clip_backend === 'directml' ? 'DirectML + CPU' : '纯 CPU'}</td>
                        <td><strong>${c.ok ? c.tps.toFixed(2) : '-'}</strong></td>
                        <td>${c.elapsed_ms ? (c.elapsed_ms / 1000).toFixed(2) + 's' : '-'}</td>
                        <td>${
                          isWinner
                            ? '<span class="status-pill ok">✓ 已选用</span>'
                            : c.ok
                              ? '<span style="color:var(--text-muted)">已测</span>'
                              : `<span style="color:var(--warn)">${escapeHtml(c.error || '不可用')}</span>`
                        }</td>
                      </tr>`;
                    })
                    .join('')}
                </tbody>
              </table>
            </div>`
          : ''
      }

      <details class="perf-advanced">
        <summary>高级手动微调（实时热重载，无需重启）</summary>
        <div class="perf-form-grid">
          <label class="perf-field">
            <span>CLIP 图像编码后端</span>
            <select id="perf-clip-backend">
              <option value="cpu" ${perf.clip_backend !== 'directml' ? 'selected' : ''}>CPU 多实例池（最稳通用）</option>
              <option value="directml" ${perf.clip_backend === 'directml' ? 'selected' : ''} ${
                hardware.directml_dll_present ? '' : 'disabled'
              }>DirectML 核显/独显（固定批次微批处理）</option>
            </select>
          </label>
          <label class="perf-field">
            <span>DirectML 固定批次大小</span>
            <select id="perf-clip-batch">
              ${[1, 2, 4, 8]
                .map((b) => `<option value="${b}" ${perf.clip_batch_size === b ? 'selected' : ''}>Batch = ${b}</option>`)
                .join('')}
            </select>
          </label>
          <label class="perf-field">
            <span>CPU CLIP 并发实例数</span>
            <input id="perf-clip-workers" type="number" min="1" max="8" value="${perf.clip_workers}" />
          </label>
          <label class="perf-field">
            <span>OCR / 人脸 CPU 实例数</span>
            <input id="perf-cpu-workers" type="number" min="1" max="10" value="${perf.cpu_workers}" />
          </label>
          <label class="perf-field">
            <span>单实例推理线程 (intra)</span>
            <select id="perf-intra-threads">
              ${[1, 2, 4, 8]
                .map((t) => `<option value="${t}" ${perf.intra_threads === t ? 'selected' : ''}>${t} 线程</option>`)
                .join('')}
            </select>
          </label>
          <label class="perf-field">
            <span>向量检索线程数</span>
            <input id="perf-vector-threads" type="number" min="1" max="${Math.min(16, hardware.logical_cores)}" value="${perf.vector_threads}" />
          </label>
        </div>
        <div style="font-size:11.5px;color:var(--text-muted);margin:8px 0 12px;line-height:1.5">
          提示：大小核 CPU 推荐单实例 2 线程配合多实例并发以避免核间同步断崖；DirectML 仅作用于固定尺寸 CLIP-Img 并在后台自动攒批，避免动态尺寸重编译卡顿。
        </div>
        <div style="display:flex;gap:8px;flex-wrap:wrap">
          <button class="btn btn-primary btn-sm" id="perf-save-btn">应用并热重载引擎</button>
          <button class="btn btn-ghost btn-sm" id="perf-reset-btn">恢复本机安全默认</button>
        </div>
      </details>
    </div>`
        : ''
    }

    <div class="panel-box">
      <h3>
        <span>本地引擎与模型状态</span>
        <span style="font-size:12px;color:var(--text-muted)">离线地理库：${storage.geo_places.toLocaleString()} 个地标</span>
      </h3>
      <div class="model-list">
        <div class="model-item">
          <div style="display:flex;justify-content:space-between;margin-bottom:6px">
            <strong>ONNX Runtime 推理引擎</strong>
            <span class="status-pill ${models.onnx_runtime_loaded ? 'ok' : 'off'}">${models.onnx_runtime_loaded ? '已就绪' : '未放入'}</span>
          </div>
          <div style="font-size:12px;color:var(--text-muted)">${escapeHtml(models.onnx_runtime_path || '支持 DirectML (Windows 核显/独显) / OpenVINO / CPU 多实例并发')}</div>
        </div>
        <div class="model-item">
          <div style="display:flex;justify-content:space-between;margin-bottom:6px">
            <strong>多模态语义搜图 (CLIP / SigLIP2)</strong>
            <span class="status-pill ${models.clip_loaded ? 'ok' : 'off'}">${models.clip_loaded ? '已就绪' : '待配置'}</span>
          </div>
          <div style="font-size:12px;color:var(--text-muted)">${escapeHtml(models.clip_name || 'models/clip/{image_encoder,text_encoder}.onnx + tokenizer.json')}</div>
        </div>
        <div class="model-item">
          <div style="display:flex;justify-content:space-between;margin-bottom:6px">
            <strong>图内文字识别 (RapidOCR / PP-OCR)</strong>
            <span class="status-pill ${models.ocr_loaded ? 'ok' : 'off'}">${models.ocr_loaded ? '已就绪' : '待配置'}</span>
          </div>
          <div style="font-size:12px;color:var(--text-muted)">Det-First 极速跳过无字照片 · models/ocr/{det,rec}.onnx + dict.txt</div>
        </div>
        <div class="model-item">
          <div style="display:flex;justify-content:space-between;margin-bottom:6px">
            <strong>人脸检测与聚类 (InsightFace)</strong>
            <span class="status-pill ${models.face_loaded ? 'ok' : 'off'}">${models.face_loaded ? '已就绪' : '待配置'}</span>
          </div>
          <div style="font-size:12px;color:var(--text-muted)">SCRFD + MobileFaceNet · models/face/{det,rec}.onnx</div>
        </div>
        <div class="model-item">
          <div style="display:flex;justify-content:space-between;margin-bottom:6px">
            <strong>纯 Rust 256维视觉特征 + 中文全文</strong>
            <span class="status-pill ok">内置开箱即用</span>
          </div>
          <div style="font-size:12px;color:var(--text-muted)">Tantivy + Jieba 中文分词 + 二值/INT8 量化向量引擎</div>
        </div>
        <div class="model-item">
          <div style="display:flex;justify-content:space-between;margin-bottom:6px">
            <strong>视频多关键帧抽帧 (FFmpeg)</strong>
            <span class="status-pill ${models.ffmpeg_available ? 'ok' : 'off'}">${models.ffmpeg_available ? '已检测' : '可选'}</span>
          </div>
          <div style="font-size:12px;color:var(--text-muted)">支持视频关键帧语义/OCR/人脸索引及精准时间点跳转</div>
        </div>
      </div>

      ${
        models.notes?.length
          ? `<div style="margin-top:12px;font-size:12.5px;color:var(--warn)">${models.notes.map((n) => `• ${escapeHtml(n)}`).join('<br/>')}</div>`
          : ''
      }

      <div class="code-guide">便携式目录结构（整体打包拷贝到任意电脑即可零配置迁移，换机自动重配）：
├── lumina.exe                  # 单可执行文件（已内嵌全部 Web 前端，支持 --autotune 启动校准）
├── ${escapeHtml(storage.data_dir)}/   # 单一数据目录（原图 + library.db + 缩略图包 + 向量与全文索引）
└── ${escapeHtml(models.models_dir)}/  # 模型目录
    ├── onnxruntime.dll         # ONNX Runtime 动态库（附带 DirectML.dll 解锁核显加速）
    ├── clip/                   # image_encoder.onnx + text_encoder.onnx + tokenizer.json [+ config.json]
    ├── ocr/                    # det.onnx + rec.onnx + dict.txt (PP-OCRv4/v5)
    ├── face/                   # det.onnx (SCRFD) + rec.onnx (w600k_mbf.onnx)
    ├── geo/                    # 可选 cities500.txt 升级全球 20 万精细地标
    └── tools/                  # 可选 ffmpeg.exe 用于视频多关键帧抽帧与检索</div>
    </div>
  `;

  viewport.querySelectorAll('[data-throttle]').forEach((btn) => {
    btn.addEventListener('click', async () => {
      await api.setThrottle(btn.dataset.throttle);
      toast(`已切换后台算力模式：${btn.querySelector('strong').textContent}`);
      renderSystemView(viewport, onRefreshGlobal);
      onRefreshGlobal();
    });
  });

  viewport.querySelectorAll('[data-lan-toggle]').forEach((btn) => {
    btn.addEventListener('click', async () => {
      const allow = btn.dataset.lanToggle === 'true';
      if (network && network.allow_lan === allow) return;
      if (!allow && location.hostname !== '127.0.0.1' && location.hostname !== 'localhost') {
        if (!confirm('你当前正通过局域网地址访问，关闭局域网访问后当前页面将断开连接（仅可在主机 127.0.0.1 重新打开）。确定关闭？')) {
          return;
        }
      }
      try {
        await api.updateNetwork(allow);
        toast(allow ? '已开启局域网访问（热生效）' : '已切换为仅限本机访问（热生效）');
        // Brief pause while HTTP listener cleanly rebinds
        setTimeout(() => {
          renderSystemView(viewport, onRefreshGlobal).catch(() => {});
        }, 380);
      } catch (err) {
        toast(`切换网络模式失败：${err.message}`);
      }
    });
  });

  viewport.querySelectorAll('[data-copy-url]').forEach((btn) => {
    btn.addEventListener('click', async () => {
      const url = btn.dataset.copyUrl;
      const ok = await copyText(url);
      toast(ok ? `已复制：${url}` : `请手动复制：${url}`);
    });
  });

  document.getElementById('sys-autotune-btn')?.addEventListener('click', async (e) => {
    const btn = e.currentTarget;
    const prog = document.getElementById('autotune-progress');
    btn.disabled = true;
    btn.textContent = '⏳ 正在本机实测校准...';
    if (prog) prog.style.display = 'block';
    try {
      const report = await api.runAutotune();
      lastAutotuneReport = report;
      const p = report.selected_profile;
      toast(
        `校准完成（${report.elapsed_sec}s）！已切换至 ${
          p.clip_backend === 'directml' ? `DirectML 核显(Batch=${p.clip_batch_size})` : `CPU(${p.clip_workers}w×${p.intra_threads}T)`
        }${p.measured_tps ? ` · ${p.measured_tps} 张/秒` : ''}`,
        4000
      );
      renderSystemView(viewport, onRefreshGlobal);
      onRefreshGlobal();
    } catch (err) {
      toast(`校准失败：${err.message}`, 4000);
      btn.disabled = false;
      btn.textContent = '⚡ 一键本机性能自校准（约 15～40 秒）';
      if (prog) prog.style.display = 'none';
    }
  });

  document.getElementById('perf-save-btn')?.addEventListener('click', async (e) => {
    const btn = e.currentTarget;
    btn.disabled = true;
    btn.textContent = '正在热重载引擎...';
    try {
      await api.updatePerf({
        clip_backend: document.getElementById('perf-clip-backend').value,
        clip_batch_size: Number(document.getElementById('perf-clip-batch').value),
        clip_workers: Number(document.getElementById('perf-clip-workers').value),
        cpu_workers: Number(document.getElementById('perf-cpu-workers').value),
        intra_threads: Number(document.getElementById('perf-intra-threads').value),
        vector_threads: Number(document.getElementById('perf-vector-threads').value),
      });
      toast('已应用新配置并完成热重载');
      renderSystemView(viewport, onRefreshGlobal);
      onRefreshGlobal();
    } catch (err) {
      toast(`应用失败：${err.message}`);
      btn.disabled = false;
      btn.textContent = '应用并热重载引擎';
    }
  });

  document.getElementById('perf-reset-btn')?.addEventListener('click', async () => {
    lastAutotuneReport = null;
    await api.resetPerf();
    toast('已恢复本机安全启发式默认配置并热重载');
    renderSystemView(viewport, onRefreshGlobal);
    onRefreshGlobal();
  });

  document.getElementById('sys-reload-models').addEventListener('click', async () => {
    const res = await api.reloadModels();
    toast(`模型已重新扫描${res.enqueued_jobs > 0 ? `，已自动排队补全 ${res.enqueued_jobs} 项索引` : ''}`);
    renderSystemView(viewport, onRefreshGlobal);
    onRefreshGlobal();
  });

  document.getElementById('sys-reindex-ai').addEventListener('click', async () => {
    const res = await api.triggerReindex('ai');
    toast(`已加入 ${res.queued} 项 AI 索引任务`);
    renderSystemView(viewport, onRefreshGlobal);
  });

  document.getElementById('sys-reindex-ft').addEventListener('click', async () => {
    const res = await api.triggerReindex('fulltext');
    toast(`已重建 ${res.queued} 张照片的中文全文索引`);
  });
}
