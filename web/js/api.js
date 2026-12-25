// Clean API client & formatting helpers

async function request(url, opts = {}) {
  const res = await fetch(url, opts);
  if (!res.ok) {
    const txt = await res.text().catch(() => res.statusText);
    throw new Error(txt || `HTTP ${res.status}`);
  }
  const ct = res.headers.get('content-type') || '';
  if (ct.includes('application/json')) return res.json();
  return res;
}

export const api = {
  getBuckets(params = {}) {
    const q = new URLSearchParams();
    if (params.favorite) q.set('favorite', 'true');
    if (params.media_type) q.set('media_type', params.media_type);
    if (params.trash) q.set('trash', 'true');
    if (params.album_id) q.set('album_id', String(params.album_id));
    if (params.person_id) q.set('person_id', String(params.person_id));
    return request(`/api/timeline/buckets?${q.toString()}`);
  },
  getBucketItems(month, params = {}, signal) {
    const q = new URLSearchParams();
    if (params.favorite) q.set('favorite', 'true');
    if (params.media_type) q.set('media_type', params.media_type);
    if (params.trash) q.set('trash', 'true');
    if (params.album_id) q.set('album_id', String(params.album_id));
    if (params.person_id) q.set('person_id', String(params.person_id));
    return request(`/api/timeline/bucket/${encodeURIComponent(month)}?${q.toString()}`, { signal });
  },
  getPhoto(id) {
    return request(`/api/photos/${id}`);
  },
  search(payload, signal) {
    return request('/api/search', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
      signal,
    });
  },
  suggest(q) {
    return request(`/api/search/suggest?q=${encodeURIComponent(q || '')}`);
  },
  findSimilar(id, limit = 48) {
    return request(`/api/photos/${id}/similar?limit=${limit}`);
  },
  searchByImage(file) {
    const fd = new FormData();
    fd.append('file', file);
    return request('/api/search/by-image', { method: 'POST', body: fd });
  },
  findDuplicates(threshold = 0.93) {
    return request(`/api/search/duplicates?threshold=${threshold}`);
  },
  getMapClusters(zoom, bbox) {
    const q = new URLSearchParams({ zoom: String(zoom) });
    if (bbox) {
      q.set('min_lat', String(bbox[0]));
      q.set('min_lon', String(bbox[1]));
      q.set('max_lat', String(bbox[2]));
      q.set('max_lon', String(bbox[3]));
    }
    return request(`/api/map/clusters?${q.toString()}`);
  },
  batchFavorite(ids, favorite) {
    return request('/api/photos/batch/favorite', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ids, favorite }),
    });
  },
  batchDelete(ids) {
    return request('/api/photos/batch/delete', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ids }),
    });
  },
  batchRestore(ids) {
    return request('/api/photos/batch/restore', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ids }),
    });
  },
  batchPermanentDelete(ids) {
    return request('/api/photos/batch/permanent-delete', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ids }),
    });
  },
  batchMetadata(payload) {
    return request('/api/photos/batch/metadata', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
  },
  batchAddTags(ids, tags) {
    return request('/api/photos/batch/tags', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ids, tags }),
    });
  },
  removeTag(photoId, tag) {
    return request(`/api/photos/${photoId}/tags/${encodeURIComponent(tag)}`, { method: 'DELETE' });
  },
  async downloadZip(ids) {
    const res = await fetch('/api/photos/batch/download', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ids }),
    });
    if (!res.ok) throw new Error('下载失败');
    const blob = await res.blob();
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `lumina_${ids.length}_photos.zip`;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 5000);
  },
  listAlbums() { return request('/api/albums'); },
  createAlbum(payload) {
    return request('/api/albums', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
  },
  deleteAlbum(id) { return request(`/api/albums/${id}`, { method: 'DELETE' }); },
  addAlbumPhotos(albumId, photoIds) {
    return request(`/api/albums/${albumId}/photos`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ photo_ids: photoIds }),
    });
  },
  listPeople() { return request('/api/people'); },
  renamePerson(id, name) {
    return request(`/api/people/${id}`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ name }),
    });
  },
  mergePeople(sourceId, targetId) {
    return request('/api/people/merge', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ source_id: sourceId, target_id: targetId }),
    });
  },
  emptyTrash() { return request('/api/trash/empty', { method: 'POST' }); },
  getSystemStatus() { return request('/api/system/status'); },
  setThrottle(mode) {
    return request('/api/system/throttle', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ mode }),
    });
  },
  reloadModels() { return request('/api/system/reload-models', { method: 'POST' }); },
  updatePerf(payload) {
    return request('/api/system/perf', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
  },
  resetPerf() { return request('/api/system/perf/reset', { method: 'POST' }); },
  runAutotune() { return request('/api/system/autotune', { method: 'POST' }); },
  updateNetwork(allow_lan) {
    return request('/api/system/network', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ allow_lan }),
    });
  },
  listUploadSessions() { return request('/api/upload/sessions'); },
  cancelUploadSession(uploadId) {
    return request(`/api/upload/session/${encodeURIComponent(uploadId)}`, { method: 'DELETE' });
  },
  getBackupOverview() { return request('/api/backup/overview'); },
  createBackupTarget(payload) {
    return request('/api/backup/targets', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
  },
  updateBackupTarget(id, payload) {
    return request(`/api/backup/targets/${id}`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
  },
  deleteBackupTarget(id) { return request(`/api/backup/targets/${id}`, { method: 'DELETE' }); },
  testBackupTargetInline(payload) {
    return request('/api/backup/test', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
  },
  testBackupTarget(id) { return request(`/api/backup/targets/${id}/test`, { method: 'POST' }); },
  runBackupTarget(id, payload = {}) {
    return request(`/api/backup/targets/${id}/run`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
  },
  cancelBackupTask() { return request('/api/backup/cancel', { method: 'POST' }); },
  listBackupSnapshots(id) { return request(`/api/backup/targets/${id}/snapshots`); },
  diffBackupSnapshot(id, snapshotId) {
    return request(`/api/backup/targets/${id}/snapshots/${encodeURIComponent(snapshotId)}/diff`);
  },
  restoreBackupSnapshot(id, payload) {
    return request(`/api/backup/targets/${id}/restore`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
  },
  pruneBackupSnapshots(id, keep_count) {
    return request(`/api/backup/targets/${id}/prune`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ keep_count }),
    });
  },
  triggerReindex(target) {
    return request('/api/system/reindex', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ target }),
    });
  },
};

export function formatBytes(bytes) {
  if (!bytes || bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let idx = 0, val = bytes;
  while (val >= 1024 && idx < units.length - 1) { val /= 1024; idx++; }
  return `${val >= 100 || idx === 0 ? val.toFixed(0) : val.toFixed(1)} ${units[idx]}`;
}

export function formatDateTime(ms) {
  if (!ms) return '-';
  const d = new Date(ms);
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

export function formatDuration(ms) {
  if (!ms) return '';
  const totalSec = Math.round(ms / 1000);
  const m = Math.floor(totalSec / 60);
  const s = totalSec % 60;
  return `${m}:${String(s).padStart(2, '0')}`;
}

export function formatMonthLabel(ym) {
  const [y, m] = (ym || '').split('-');
  if (!y || !m) return ym || '未知时间';
  return `${y} 年 ${parseInt(m, 10)} 月`;
}

export function toast(msg, ms = 2600) {
  const c = document.getElementById('toast-container');
  const el = document.createElement('div');
  el.className = 'toast';
  el.textContent = msg;
  c.appendChild(el);
  setTimeout(() => { el.style.opacity = '0'; el.style.transition = 'opacity 0.25s'; }, ms - 250);
  setTimeout(() => el.remove(), ms);
}

export function escapeHtml(str) {
  return String(str ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

export async function copyText(text) {
  const s = String(text ?? '');
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(s);
      return true;
    }
  } catch {}
  try {
    const ta = document.createElement('textarea');
    ta.value = s;
    ta.setAttribute('readonly', '');
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand('copy');
    ta.remove();
    return ok;
  } catch {
    return false;
  }
}
