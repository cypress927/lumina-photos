import { api, escapeHtml, formatBytes, formatDateTime, toast } from './api.js';

let activeTargetForSnapshots = null;
let cachedSnapshots = null;
let wasRunning = false;

export function updateBackupProgressLive(prog, onFinished) {
  const banner = document.getElementById('backup-live-banner');
  if (!banner) {
    if (wasRunning && !prog.running) {
      wasRunning = false;
      toast(prog.message || '备份/恢复任务已结束', 4000);
      onFinished?.();
    } else if (prog.running) {
      wasRunning = true;
    }
    return;
  }

  if (prog.running) {
    wasRunning = true;
    banner.classList.remove('hidden');
    const pct = prog.total_bytes > 0
      ? Math.min(100, Math.round((prog.done_bytes / prog.total_bytes) * 100))
      : (prog.total_files > 0 ? Math.min(100, Math.round((prog.done_files / prog.total_files) * 100)) : 0);
    const kindLabel = prog.kind === 'restore' ? '快照恢复中' : '增量备份中';
    banner.innerHTML = `
      <div style="display:flex;justify-content:space-between;align-items:center;gap:10px;flex-wrap:wrap">
        <div>
          <strong>⏳ ${kindLabel} · ${escapeHtml(prog.target_name || '')}</strong>
          <span style="margin-left:8px;font-size:12px;color:var(--text-muted)">${escapeHtml(prog.phase || '')}</span>
        </div>
        <button class="btn btn-danger btn-xs" id="bk-cancel-btn">取消任务</button>
      </div>
      <div class="bk-prog-bar"><div style="width:${pct}%"></div></div>
      <div style="display:flex;justify-content:space-between;font-size:12px;color:var(--text-muted);flex-wrap:wrap;gap:6px">
        <span>进度 ${prog.done_files}/${prog.total_files} · 跳过 ${prog.skipped_files} · ${formatBytes(prog.done_bytes)} / ${formatBytes(prog.total_bytes)} (${pct}%)</span>
        <span>${prog.current_file ? escapeHtml(prog.current_file) : ''}${prog.speed_bps ? ` · ${formatBytes(prog.speed_bps)}/s` : ''}</span>
      </div>
    `;
    banner.querySelector('#bk-cancel-btn')?.addEventListener('click', async () => {
      await api.cancelBackupTask();
      toast('已发送取消指令，正在安全中止...');
    });
  } else {
    banner.classList.add('hidden');
    if (wasRunning) {
      wasRunning = false;
      toast(prog.message || '任务已完成', 4200);
      onFinished?.();
    }
  }
}

function formatSchedule(t) {
  if (!t.schedule_enabled) return '仅手动备份';
  const h = t.schedule_interval_hours;
  const hourStr = t.schedule_hour >= 0 ? ` (${String(t.schedule_hour).padStart(2, '0')}:00)` : '';
  if (h === 24) return `每天自动增量${hourStr}`;
  if (h === 168) return `每周自动增量${hourStr}`;
  return `每 ${h} 小时自动增量`;
}

export async function renderBackupView(viewport, { openModal, onRefreshGlobal }) {
  const data = await api.getBackupOverview();
  const { targets, runs, progress } = data;
  wasRunning = !!progress?.running;

  if (activeTargetForSnapshots && !targets.some((t) => t.id === activeTargetForSnapshots)) {
    activeTargetForSnapshots = null;
    cachedSnapshots = null;
  }

  viewport.innerHTML = `
    <div class="view-header">
      <div>
        <span class="view-title">备份与恢复中心</span>
        <span style="color:var(--text-muted);font-size:12.5px;margin-left:8px">支持本地/NAS共享目录与 FTP 增量备份、定时任务、历史时间点恢复</span>
      </div>
      <button class="btn btn-primary btn-sm" id="bk-add-target-btn">+ 新增备份目标</button>
    </div>

    <div id="backup-live-banner" class="panel-box bk-live-banner ${progress?.running ? '' : 'hidden'}"></div>

    <div class="panel-box">
      <h3>
        <span>备份目标 (${targets.length})</span>
        <span style="font-size:12px;color:var(--text-muted)">原图按 BLAKE3 对象池永久去重，每次增量仅传新增文件</span>
      </h3>
      ${
        targets.length === 0
          ? `<div class="empty-state" style="margin:24px auto">
              <h2>尚未配置备份目标</h2>
              <p>点击右上角「+ 新增备份目标」，配置外接移动硬盘、局域网 NAS 共享目录或远程 FTP 服务器，即可开启增量备份与定时自动备份。</p>
            </div>`
          : `<div class="bk-target-list">
              ${targets
                .map((t) => {
                  const destText =
                    t.kind === 'ftp'
                      ? `ftp://${t.ftp_user ? `${t.ftp_user}@` : ''}${t.ftp_host}:${t.ftp_port}/${String(t.remote_path || '').replace(/^\/+/, '')}`
                      : t.remote_path;
                  const stPill =
                    t.last_status === 'success'
                      ? '<span class="status-pill ok">上次成功</span>'
                      : t.last_status === 'failed'
                        ? '<span class="status-pill off" style="color:var(--danger)">上次失败</span>'
                        : '<span class="status-pill off">未执行</span>';
                  return `<div class="bk-target-card ${activeTargetForSnapshots === t.id ? 'active' : ''}" data-target-id="${t.id}">
                    <div class="bk-target-head">
                      <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap">
                        <strong>${escapeHtml(t.name)}</strong>
                        <span class="status-pill accent">${t.kind === 'ftp' ? 'FTP 远端' : '本地 / SMB 共享'}</span>
                        ${stPill}
                      </div>
                      <div style="display:flex;gap:6px;flex-wrap:wrap">
                        <button class="btn btn-ghost btn-xs" data-test-id="${t.id}">测试连接</button>
                        <button class="btn btn-ghost btn-xs" data-edit-id="${t.id}">编辑</button>
                        <button class="btn btn-danger btn-xs" data-del-id="${t.id}">删除</button>
                      </div>
                    </div>
                    <div class="bk-target-path"><code>${escapeHtml(destText)}</code></div>
                    <div class="bk-target-meta">
                      <span>${formatSchedule(t)}</span>
                      <span>·</span>
                      <span>${t.retention_count > 0 ? `保留最近 ${t.retention_count} 份快照` : '保留全部历史快照'}</span>
                      <span>·</span>
                      <span>上次备份：${t.last_backup_at ? formatDateTime(t.last_backup_at) : '从未'}</span>
                    </div>
                    <div class="bk-target-actions">
                      <label class="bk-inline-check" title="勾选后会连同 CLIP/人脸向量、缩略图包和中文全文索引一起打包备份；不勾选则只备原图与数据库，省空间更快速">
                        <input type="checkbox" data-run-idx="${t.id}" ${t.include_indexes ? 'checked' : ''} />
                        <span>本次连同全部索引一起备份</span>
                      </label>
                      <div style="display:flex;gap:8px;flex-wrap:wrap;margin-left:auto">
                        <button class="btn btn-primary btn-sm" data-run-id="${t.id}">⚡ 立即增量备份</button>
                        <button class="btn btn-ghost btn-sm" data-snaps-id="${t.id}">📂 快照列表与恢复</button>
                      </div>
                    </div>
                  </div>`;
                })
                .join('')}
            </div>`
      }
    </div>

    <div id="bk-snapshots-panel" class="panel-box ${activeTargetForSnapshots ? '' : 'hidden'}">
      <div id="bk-snapshots-inner"></div>
    </div>

    <div class="panel-box">
      <h3>
        <span>最近备份与恢复记录</span>
        <span style="font-size:12px;color:var(--text-muted)">最近 ${runs.length} 条</span>
      </h3>
      ${
        runs.length === 0
          ? `<div style="font-size:12.5px;color:var(--text-muted)">暂无执行记录</div>`
          : `<div class="perf-report" style="margin-top:0">
              <table class="perf-table">
                <thead>
                  <tr><th>时间</th><th>目标</th><th>操作</th><th>索引</th><th>传输 / 跳过</th><th>状态</th><th>说明</th></tr>
                </thead>
                <tbody>
                  ${runs
                    .map((r) => {
                      const kindTxt = r.kind === 'restore' ? '恢复' : r.kind === 'prune' ? '清理GC' : '增量备份';
                      const pillCls = r.status === 'success' ? 'ok' : 'off';
                      const stTxt = r.status === 'success' ? '成功' : r.status === 'cancelled' ? '已取消' : '失败';
                      return `<tr>
                        <td style="white-space:nowrap">${formatDateTime(r.started_at)}</td>
                        <td>${escapeHtml(r.target_name)}</td>
                        <td>${kindTxt}</td>
                        <td>${r.include_indexes ? '含索引' : '仅照片/库'}</td>
                        <td style="white-space:nowrap">${r.transferred_files} 项 (${formatBytes(r.transferred_bytes)}) / 跳过 ${r.skipped_files}</td>
                        <td><span class="status-pill ${pillCls}">${stTxt}</span></td>
                        <td style="max-width:340px;font-size:12px;color:var(--text-muted)">${escapeHtml(r.message || '')}</td>
                      </tr>`;
                    })
                    .join('')}
                </tbody>
              </table>
            </div>`
      }
    </div>
  `;

  if (progress?.running) {
    updateBackupProgressLive(progress, () => renderBackupView(viewport, { openModal, onRefreshGlobal }));
  }

  const showTargetModal = (existing = null) => {
    const isEdit = !!existing;
    const kind = existing?.kind || 'ftp';
    const bodyHtml = `
      <div class="modal-field">
        <label>目标名称</label>
        <input id="bk-f-name" type="text" placeholder="如：家里群晖 FTP / 移动硬盘备份" value="${escapeHtml(existing?.name || '')}" />
      </div>
      <div class="modal-field">
        <label>存储协议</label>
        <select id="bk-f-kind">
          <option value="ftp" ${kind === 'ftp' ? 'selected' : ''}>FTP 远程服务器 (PASV 二进制流式)</option>
          <option value="local" ${kind === 'local' ? 'selected' : ''}>本地目录 / 移动硬盘 / 局域网 SMB 共享</option>
        </select>
      </div>
      <div id="bk-ftp-fields" class="${kind === 'ftp' ? '' : 'hidden'}">
        <div style="display:grid;grid-template-columns:2fr 1fr;gap:8px">
          <div class="modal-field">
            <label>FTP 主机 / IP</label>
            <input id="bk-f-host" type="text" placeholder="192.168.1.100" value="${escapeHtml(existing?.ftp_host || '')}" />
          </div>
          <div class="modal-field">
            <label>端口</label>
            <input id="bk-f-port" type="number" min="1" max="65535" value="${existing?.ftp_port || 21}" />
          </div>
        </div>
        <div style="display:grid;grid-template-columns:1fr 1fr;gap:8px">
          <div class="modal-field">
            <label>FTP 用户名</label>
            <input id="bk-f-user" type="text" placeholder="留空则 anonymous" value="${escapeHtml(existing?.ftp_user || '')}" />
          </div>
          <div class="modal-field">
            <label>FTP 密码${existing?.has_password ? '（留空保留原密码）' : ''}</label>
            <input id="bk-f-pass" type="password" placeholder="${existing?.has_password ? '••••••' : '输入密码'}" />
          </div>
        </div>
      </div>
      <div class="modal-field">
        <label id="bk-path-label">${kind === 'ftp' ? 'FTP 远端目录路径' : '本地或共享目录路径'}</label>
        <input id="bk-f-path" type="text" placeholder="${kind === 'ftp' ? '/lumina-backup' : 'D:\\LuminaBackup 或 \\\\NAS\\Photos\\Backup'}" value="${escapeHtml(existing?.remote_path || (kind === 'ftp' ? '/lumina-backup' : ''))}" />
      </div>
      <div class="modal-field">
        <label style="display:flex;align-items:center;gap:6px;cursor:pointer;color:var(--text)">
          <input id="bk-f-idx" type="checkbox" style="height:auto" ${existing?.include_indexes ? 'checked' : ''} />
          <span>默认连同全部索引一起备份（向量 / 缩略图包 / 全文索引）</span>
        </label>
      </div>
      <div class="modal-field">
        <label style="display:flex;align-items:center;gap:6px;cursor:pointer;color:var(--text)">
          <input id="bk-f-sched" type="checkbox" style="height:auto" ${existing?.schedule_enabled ? 'checked' : ''} />
          <span>启用定时自动增量备份</span>
        </label>
      </div>
      <div id="bk-sched-fields" style="display:grid;grid-template-columns:1fr 1fr 1fr;gap:8px" class="${existing?.schedule_enabled ? '' : 'hidden'}">
        <div class="modal-field">
          <label>备份周期</label>
          <select id="bk-f-interval">
            ${[
              [1, '每 1 小时'],
              [6, '每 6 小时'],
              [12, '每 12 小时'],
              [24, '每天一次'],
              [168, '每周一次'],
            ]
              .map(([v, lbl]) => `<option value="${v}" ${(existing?.schedule_interval_hours || 24) === v ? 'selected' : ''}>${lbl}</option>`)
              .join('')}
          </select>
        </div>
        <div class="modal-field">
          <label>首选时段</label>
          <select id="bk-f-hour">
            <option value="-1" ${existing?.schedule_hour === -1 ? 'selected' : ''}>按固定间隔</option>
            ${Array.from({ length: 24 }, (_, h) => `<option value="${h}" ${(existing?.schedule_hour ?? 3) === h ? 'selected' : ''}>${String(h).padStart(2, '0')}:00</option>`).join('')}
          </select>
        </div>
        <div class="modal-field">
          <label>保留快照数</label>
          <input id="bk-f-ret" type="number" min="0" max="365" value="${existing?.retention_count ?? 14}" title="0 表示全部保留，大于 0 则自动清理旧快照" />
        </div>
      </div>
      <div style="margin-top:6px">
        <button type="button" class="btn btn-ghost btn-xs" id="bk-f-test">测试连接与写入权限</button>
        <span id="bk-f-test-msg" style="font-size:12px;margin-left:8px;color:var(--text-muted)"></span>
      </div>
    `;

    const collectPayload = () => ({
      name: document.getElementById('bk-f-name').value.trim(),
      kind: document.getElementById('bk-f-kind').value,
      remote_path: document.getElementById('bk-f-path').value.trim(),
      ftp_host: document.getElementById('bk-f-host').value.trim() || null,
      ftp_port: Number(document.getElementById('bk-f-port').value) || 21,
      ftp_user: document.getElementById('bk-f-user').value.trim() || null,
      ftp_pass: document.getElementById('bk-f-pass').value || null,
      include_indexes: document.getElementById('bk-f-idx').checked,
      schedule_enabled: document.getElementById('bk-f-sched').checked,
      schedule_interval_hours: Number(document.getElementById('bk-f-interval').value) || 24,
      schedule_hour: Number(document.getElementById('bk-f-hour').value),
      retention_count: Number(document.getElementById('bk-f-ret').value) || 0,
    });

    openModal(isEdit ? '编辑备份目标' : '新增备份目标', bodyHtml, async () => {
      const p = collectPayload();
      if (!p.name || !p.remote_path) {
        toast('请填写名称与目标路径');
        throw new Error('invalid');
      }
      if (isEdit) await api.updateBackupTarget(existing.id, p);
      else await api.createBackupTarget(p);
      toast(isEdit ? '备份目标已更新' : '备份目标已创建');
      renderBackupView(viewport, { openModal, onRefreshGlobal });
    });

    const kindSel = document.getElementById('bk-f-kind');
    const schedChk = document.getElementById('bk-f-sched');
    kindSel?.addEventListener('change', () => {
      const isFtp = kindSel.value === 'ftp';
      document.getElementById('bk-ftp-fields')?.classList.toggle('hidden', !isFtp);
      const lbl = document.getElementById('bk-path-label');
      if (lbl) lbl.textContent = isFtp ? 'FTP 远端目录路径' : '本地或共享目录路径';
    });
    schedChk?.addEventListener('change', () => {
      document.getElementById('bk-sched-fields')?.classList.toggle('hidden', !schedChk.checked);
    });
    document.getElementById('bk-f-test')?.addEventListener('click', async () => {
      const msgEl = document.getElementById('bk-f-test-msg');
      msgEl.textContent = '正在连接校验...';
      msgEl.style.color = 'var(--text-muted)';
      try {
        const res = await api.testBackupTargetInline(collectPayload());
        msgEl.textContent = `✓ ${res.message}`;
        msgEl.style.color = 'var(--success)';
      } catch (e) {
        msgEl.textContent = `✕ ${e.message}`;
        msgEl.style.color = 'var(--danger)';
      }
    });
  };

  const loadSnapshotsFor = async (targetId) => {
    const target = targets.find((t) => t.id === targetId);
    if (!target) return;
    activeTargetForSnapshots = targetId;
    const panel = document.getElementById('bk-snapshots-panel');
    const inner = document.getElementById('bk-snapshots-inner');
    panel.classList.remove('hidden');
    inner.innerHTML = `<div style="font-size:13px;color:var(--text-muted)">正在从「${escapeHtml(target.name)}」拉取远端快照清单...</div>`;

    try {
      const res = await api.listBackupSnapshots(targetId);
      cachedSnapshots = res.snapshots || [];
      renderSnapshotsPanel(inner, target, cachedSnapshots);
    } catch (e) {
      inner.innerHTML = `<div style="color:var(--danger);font-size:13px">拉取远端快照失败：${escapeHtml(e.message)}</div>`;
    }
  };

  const renderSnapshotsPanel = (inner, target, snaps) => {
    inner.innerHTML = `
      <h3>
        <span>「${escapeHtml(target.name)}」远端历史快照 (${snaps.length})</span>
        <div style="display:flex;gap:8px;flex-wrap:wrap">
          <button class="btn btn-ghost btn-xs" id="bk-refresh-snaps">↻ 刷新</button>
          ${snaps.length > 1 ? `<button class="btn btn-ghost btn-xs" id="bk-prune-snaps">清理旧快照 (GC)</button>` : ''}
        </div>
      </h3>
      ${
        snaps.length === 0
          ? `<div style="font-size:12.5px;color:var(--text-muted)">远端尚无备份快照，点击上方「立即增量备份」创建第一个时间点快照。</div>`
          : `<div class="perf-report" style="margin-top:0">
              <table class="perf-table">
                <thead>
                  <tr><th>快照时间</th><th>快照 ID</th><th>内容规模</th><th>本次增量</th><th>索引包</th><th>操作</th></tr>
                </thead>
                <tbody>
                  ${snaps
                    .map(
                      (s) => `<tr>
                        <td style="white-space:nowrap">${formatDateTime(s.created_at)}</td>
                        <td><code>${escapeHtml(s.snapshot_id)}</code></td>
                        <td>${s.total_photos} 项（视频 ${s.total_videos}）· ${formatBytes(s.total_bytes)}</td>
                        <td>+${s.uploaded_new_files} 项</td>
                        <td><span class="status-pill ${s.has_indexes ? 'ok' : 'off'}">${s.has_indexes ? '含全部索引' : '仅照片/库'}</span></td>
                        <td style="white-space:nowrap">
                          <button class="btn btn-ghost btn-xs" data-diff-snap="${escapeHtml(s.snapshot_id)}">检查缺失</button>
                          <button class="btn btn-primary btn-xs" data-restore-snap="${escapeHtml(s.snapshot_id)}">恢复</button>
                        </td>
                      </tr>`
                    )
                    .join('')}
                </tbody>
              </table>
            </div>
            <div id="bk-diff-result" style="margin-top:10px"></div>`
      }
    `;

    inner.querySelector('#bk-refresh-snaps')?.addEventListener('click', () => loadSnapshotsFor(target.id));
    inner.querySelector('#bk-prune-snaps')?.addEventListener('click', async () => {
      const keep = prompt('保留最近多少份快照？（其余过期快照与无引用远端对象将被清理）', String(target.retention_count || 7));
      if (!keep) return;
      const n = Math.max(1, Number(keep));
      try {
        toast('正在清理过期快照与孤儿对象...');
        const r = await api.pruneBackupSnapshots(target.id, n);
        toast(`清理完成：删除 ${r.removed_snapshots.length} 个快照、回收 ${r.removed_objects} 个远端文件`, 4000);
        loadSnapshotsFor(target.id);
      } catch (e) {
        toast(`清理失败：${e.message}`);
      }
    });

    inner.querySelectorAll('[data-diff-snap]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        const sid = btn.dataset.diffSnap;
        const box = inner.querySelector('#bk-diff-result');
        box.innerHTML = `<div style="font-size:12.5px;color:var(--text-muted)">正在比对快照 ${escapeHtml(sid)} 与本地图库差异...</div>`;
        try {
          const d = await api.diffBackupSnapshot(target.id, sid);
          box.innerHTML = `<div class="lan-url-box" style="margin-top:0">
            <strong>快照 ${escapeHtml(d.snapshot_id)} 差异报告：</strong>
            快照共 <b>${d.total_photos}</b> 项 · 本地已有 <b>${d.already_local}</b> 项 ·
            <span style="color:var(--accent)">本地缺失 <b>${d.missing_local}</b> 项（约 ${formatBytes(d.missing_bytes)}）</span> ·
            ${d.has_indexes ? '包含完整索引包' : '未包含索引包'}
            ${
              d.sample_missing_filenames?.length
                ? `<div style="font-size:11.5px;color:var(--text-muted);margin-top:6px">缺失示例：${d.sample_missing_filenames.map(escapeHtml).join('、')}${d.missing_local > d.sample_missing_filenames.length ? ' 等' : ''}</div>`
                : ''
            }
          </div>`;
        } catch (e) {
          box.innerHTML = `<div style="color:var(--danger);font-size:12.5px">比对失败：${escapeHtml(e.message)}</div>`;
        }
      });
    });

    inner.querySelectorAll('[data-restore-snap]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const sid = btn.dataset.restoreSnap;
        const snap = snaps.find((x) => x.snapshot_id === sid);
        const hasIdx = !!snap?.has_indexes;
        openModal(
          `从快照恢复 (${sid})`,
          `<div class="modal-field">
            <label>恢复范围</label>
            <select id="bk-r-mode">
              <option value="missing_only" selected>智能补全缺失照片（推荐：仅找回本地缺失的照片，绝不影响新照片）</option>
              <option value="full">整库完整还原 / 新机恢复（按快照全面恢复全部照片、相册、标签与人物）</option>
            </select>
          </div>
          <div class="modal-field">
            <label style="display:flex;align-items:center;gap:6px;cursor:pointer;color:var(--text)">
              <input id="bk-r-idx" type="checkbox" style="height:auto" ${hasIdx ? 'checked' : 'disabled'} />
              <span>${
                hasIdx
                  ? '同时恢复快照中的全部索引（CLIP/人脸向量 + OCR + 缩略图包，免重跑 AI）'
                  : '该快照备份时未包含索引包（将仅恢复照片与元数据）'
              }</span>
            </label>
            <div style="font-size:11.5px;color:var(--text-muted);margin-top:4px">
              取消勾选可「只恢复照片与元数据、不恢复索引」，跳过下载索引包，由本机按需生成缩略图与索引。
            </div>
          </div>`,
          async () => {
            const mode = document.getElementById('bk-r-mode').value;
            const restore_indexes = hasIdx && document.getElementById('bk-r-idx').checked;
            await api.restoreBackupSnapshot(target.id, { snapshot_id: sid, mode, restore_indexes });
            toast('已启动快照恢复任务，进度将实时更新');
          }
        );
      });
    });
  };

  document.getElementById('bk-add-target-btn')?.addEventListener('click', () => showTargetModal(null));

  viewport.querySelectorAll('[data-edit-id]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const t = targets.find((x) => x.id === Number(btn.dataset.editId));
      if (t) showTargetModal(t);
    });
  });

  viewport.querySelectorAll('[data-del-id]').forEach((btn) => {
    btn.addEventListener('click', async () => {
      if (!confirm('确认删除该备份目标配置？（不会删除远端已保存的备份文件）')) return;
      await api.deleteBackupTarget(Number(btn.dataset.delId));
      toast('备份目标已删除');
      renderBackupView(viewport, { openModal, onRefreshGlobal });
    });
  });

  viewport.querySelectorAll('[data-test-id]').forEach((btn) => {
    btn.addEventListener('click', async () => {
      const id = Number(btn.dataset.testId);
      toast('正在测试远端连接...');
      try {
        const res = await api.testBackupTarget(id);
        toast(`✓ ${res.message}`, 3500);
      } catch (e) {
        toast(`连接失败：${e.message}`, 4000);
      }
    });
  });

  viewport.querySelectorAll('[data-run-id]').forEach((btn) => {
    btn.addEventListener('click', async () => {
      const id = Number(btn.dataset.runId);
      const chk = viewport.querySelector(`[data-run-idx="${id}"]`);
      const include_indexes = chk ? chk.checked : undefined;
      try {
        await api.runBackupTarget(id, { include_indexes });
        toast('已启动增量备份任务');
      } catch (e) {
        toast(`启动备份失败：${e.message}`, 4000);
      }
    });
  });

  viewport.querySelectorAll('[data-snaps-id]').forEach((btn) => {
    btn.addEventListener('click', () => loadSnapshotsFor(Number(btn.dataset.snapsId)));
  });

  if (activeTargetForSnapshots) {
    loadSnapshotsFor(activeTargetForSnapshots);
  }
}
