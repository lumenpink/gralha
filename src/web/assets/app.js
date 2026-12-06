(() => {
  const state = {
    me: null,
    lessons: [],
    currentAudio: null,
    currentStem: null,
    activeSyncStem: null,
    lastActiveSeg: null,
  };

  const audioEl = document.getElementById('global-audio');
  const playerTitle = document.getElementById('player-title');
  const btnOpenSync = document.getElementById('btn-open-in-sync');

  function formatTime(secs) {
    const t = Math.max(0, Math.floor(secs || 0));
    const s = t % 60;
    const m = Math.floor(t / 60) % 60;
    const h = Math.floor(t / 3600);
    const pad = (n) => String(n).padStart(2, '0');
    return h > 0 ? `${pad(h)}:${pad(m)}:${pad(s)}` : `${pad(m)}:${pad(s)}`;
  }

  function escapeHtml(str) {
    return String(str)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  function switchTab(tabName) {
    document.querySelectorAll('.tab').forEach((btn) => {
      btn.classList.toggle('active', btn.dataset.tab === tabName);
    });
    document.querySelectorAll('.panel').forEach((panel) => {
      panel.classList.toggle('active', panel.id === `panel-${tabName}`);
    });
  }

  function playAudioAt(filename, stem, startSec) {
    if (!filename) return;
    const targetUrl = `/api/audio/${encodeURIComponent(filename)}`;
    const isSame = state.currentAudio === filename && audioEl.getAttribute('data-src') === targetUrl;

    state.currentAudio = filename;
    state.currentStem = stem || filename.replace(/\.[^.]+$/, '');
    playerTitle.textContent = filename;
    btnOpenSync.classList.remove('hidden');

    const seekAndPlay = () => {
      if (typeof startSec === 'number' && !Number.isNaN(startSec)) {
        audioEl.currentTime = startSec;
      }
      audioEl.play().catch(() => {});
    };

    if (!isSame) {
      audioEl.setAttribute('data-src', targetUrl);
      audioEl.src = targetUrl;
      audioEl.addEventListener('loadedmetadata', seekAndPlay, { once: true });
    } else if (audioEl.readyState >= 1) {
      seekAndPlay();
    } else {
      audioEl.addEventListener('loadedmetadata', seekAndPlay, { once: true });
    }
  }

  async function loadMe() {
    const resp = await fetch('/api/me');
    if (!resp.ok) return;
    state.me = await resp.json();
    document.getElementById('user-pill').textContent = state.me.display_name || state.me.username;
    document.getElementById('speaker-label-input').value = state.me.dominant_speaker_label || 'Professora';
    document.getElementById('webdav-url').textContent = `${window.location.origin}${state.me.webdav_path}`;
    if (state.me.is_admin) {
      document.getElementById('tab-btn-sistema').classList.remove('hidden');
    }
  }

  async function loadLessons() {
    const resp = await fetch('/api/lessons');
    if (!resp.ok) return;
    state.lessons = await resp.json();
    const selectors = [
      document.getElementById('sync-lesson-select'),
      document.getElementById('summary-lesson-select'),
      document.getElementById('txt-lesson-select'),
    ];
    for (const sel of selectors) {
      const prev = sel.value;
      sel.innerHTML = '';
      if (state.lessons.length === 0) {
        const opt = document.createElement('option');
        opt.value = '';
        opt.textContent = 'Nenhuma aula processada ainda';
        sel.appendChild(opt);
        continue;
      }
      for (const lesson of state.lessons) {
        const opt = document.createElement('option');
        opt.value = lesson.stem;
        opt.textContent = lesson.stem;
        sel.appendChild(opt);
      }
      if (prev && state.lessons.some((l) => l.stem === prev)) {
        sel.value = prev;
      }
    }
  }

  async function loadSyncLesson(stem) {
    const container = document.getElementById('sync-container');
    state.activeSyncStem = stem || null;
    state.lastActiveSeg = null;
    if (!stem) {
      container.innerHTML = '<p class="muted">Nenhuma aula disponível.</p>';
      return;
    }
    const resp = await fetch(`/api/lessons/${encodeURIComponent(stem)}/json`);
    if (!resp.ok) {
      container.innerHTML = '<p class="muted">Transcrição não encontrada.</p>';
      return;
    }
    const payload = await resp.json();
    const label = payload.dominant_speaker_label || 'Professora';
    const segments = payload.document.segmentos || [];

    const durations = {};
    for (const s of segments) {
      if (s.speaker) durations[s.speaker] = (durations[s.speaker] || 0) + Math.max(0, s.end - s.start);
    }
    const dominantRaw = Object.keys(durations).sort((a, b) => durations[b] - durations[a])[0] || 'SPEAKER_00';

    container.innerHTML = segments
      .filter((s) => (s.text || '').trim().length > 0)
      .map((s) => {
        const sp = s.speaker || dominantRaw;
        const spLabel = sp === dominantRaw ? label : `Participante (${sp})`;
        return `<div class="seg-sync" data-audio="${escapeHtml(payload.document.arquivo_audio)}" data-stem="${escapeHtml(stem)}" data-start="${Number(s.start).toFixed(2)}" data-end="${Number(s.end).toFixed(2)}">
          <span class="seg-ts">[${formatTime(s.start)}]</span>
          <span class="seg-spk">${escapeHtml(spLabel)}:</span>
          <span class="seg-txt">${escapeHtml(s.text)}</span>
        </div>`;
      })
      .join('');
    applySyncFilter();
  }

  function applySyncFilter() {
    const term = (document.getElementById('sync-filter-input').value || '').trim().toLowerCase();
    document.querySelectorAll('#sync-container .seg-sync').forEach((el) => {
      const txt = el.textContent.toLowerCase();
      el.classList.toggle('hidden', term.length > 0 && !txt.includes(term));
    });
  }

  async function loadSummary(stem) {
    const el = document.getElementById('summary-content');
    if (!stem) {
      el.innerHTML = '<p class="muted">Nenhuma aula selecionada.</p>';
      return;
    }
    const resp = await fetch(`/api/lessons/${encodeURIComponent(stem)}/summary`);
    if (!resp.ok) {
      el.innerHTML = '<p class="muted">Resumo ainda não gerado para esta aula.</p>';
      return;
    }
    const text = await resp.text();
    el.innerHTML = `<pre style="white-space:pre-wrap;font-family:inherit;margin:0">${escapeHtml(text)}</pre>`;
  }

  async function loadTxt(stem) {
    const mode = document.getElementById('txt-mode-select').value;
    const area = document.getElementById('txt-content');
    const dl = document.getElementById('btn-download-txt');
    if (!stem) {
      area.value = '';
      dl.href = '#';
      return;
    }
    const url = `/api/lessons/${encodeURIComponent(stem)}/txt?mode=${encodeURIComponent(mode)}`;
    dl.href = `${url}&download=1`;
    const resp = await fetch(url);
    area.value = resp.ok ? await resp.text() : 'Transcrição não encontrada.';
  }

  async function loadAdminPanel() {
    if (!state.me || !state.me.is_admin) return;
    const [h, q, l] = await Promise.all([
      fetch('/api/admin/health').then((r) => (r.ok ? r.json() : null)),
      fetch('/api/admin/queue').then((r) => (r.ok ? r.json() : null)),
      fetch('/api/admin/logs?tail=80').then((r) => (r.ok ? r.json() : null)),
    ]);
    if (h) document.getElementById('admin-health').textContent = JSON.stringify(h, null, 2);
    if (q) document.getElementById('admin-queue').textContent = JSON.stringify(q, null, 2);
    if (l) document.getElementById('admin-logs').textContent = (l.lines || []).join('\n') || 'Sem logs recentes.';
  }

  function connectSse() {
    const banner = document.getElementById('status-banner');
    let lastJson = '';
    const es = new EventSource('/api/status/stream');
    es.onmessage = (ev) => {
      if (ev.data === lastJson) return;
      lastJson = ev.data;
      try {
        const data = JSON.parse(ev.data);
        if (data.type === 'idle') {
          banner.className = 'status-banner idle';
          banner.innerHTML = '<strong>Fila de ingestão:</strong> Ociosa (aguardando áudios na pasta <code>entrada/</code> ou WebDAV)';
        } else if (data.type === 'processing') {
          banner.className = 'status-banner active-job';
          banner.innerHTML = `<div><strong>Processando:</strong> ${escapeHtml(data.filename)} &mdash; <em>${escapeHtml(data.stage)}</em> (${data.pct}%)</div>
            <div class="progress-track"><div class="progress-fill" style="width:${data.pct}%"></div></div>`;
        } else if (data.type === 'downloading') {
          banner.className = 'status-banner active-job';
          banner.innerHTML = `<div><strong>Baixando modelo:</strong> ${escapeHtml(data.model)} (${data.pct}%)</div>
            <div class="progress-track"><div class="progress-fill" style="width:${data.pct}%"></div></div>`;
        } else if (data.type === 'completed') {
          loadLessons();
        }
      } catch (_) {}
    };
  }

  document.querySelectorAll('.tab').forEach((btn) => {
    btn.addEventListener('click', () => {
      const t = btn.dataset.tab;
      switchTab(t);
      if (t === 'leitor') loadSyncLesson(document.getElementById('sync-lesson-select').value);
      if (t === 'resumos') loadSummary(document.getElementById('summary-lesson-select').value);
      if (t === 'txt') loadTxt(document.getElementById('txt-lesson-select').value);
      if (t === 'sistema') loadAdminPanel();
    });
  });

  document.getElementById('search-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const q = document.getElementById('search-input').value.trim();
    const box = document.getElementById('search-results');
    if (!q) return;
    const resp = await fetch(`/api/search?q=${encodeURIComponent(q)}&limit=5`);
    const hits = resp.ok ? await resp.json() : [];
    if (hits.length === 0) {
      box.innerHTML = '<p class="muted">Nenhum trecho encontrado.</p>';
      return;
    }
    box.innerHTML = hits
      .map((h) => `<div class="result-item">
        <div><strong>${escapeHtml(h.arquivo_audio)}</strong> &mdash; <code>[${formatTime(h.inicio_seg)}]</code> (${escapeHtml(h.falante_principal)})</div>
        <p>${escapeHtml(h.texto)}</p>
        <button type="button" class="btn-secondary btn-play-hit" data-audio="${escapeHtml(h.arquivo_audio)}" data-start="${h.inicio_seg}">Ouvir a partir de ${formatTime(h.inicio_seg)}</button>
      </div>`)
      .join('');
  });

  document.getElementById('search-results').addEventListener('click', (e) => {
    const btn = e.target.closest('.btn-play-hit');
    if (!btn) return;
    playAudioAt(btn.dataset.audio, null, parseFloat(btn.dataset.start || '0'));
  });

  document.getElementById('sync-container').addEventListener('click', (e) => {
    const seg = e.target.closest('.seg-sync');
    if (!seg) return;
    playAudioAt(seg.dataset.audio, seg.dataset.stem, parseFloat(seg.dataset.start || '0'));
  });

  audioEl.addEventListener('timeupdate', () => {
    if (!state.currentStem || state.currentStem !== state.activeSyncStem) return;
    const t = audioEl.currentTime;
    const segs = document.querySelectorAll('#sync-container .seg-sync');
    let active = null;
    for (const s of segs) {
      const ini = parseFloat(s.dataset.start || '0');
      const fim = parseFloat(s.dataset.end || '0');
      if (t >= ini && t <= fim) {
        active = s;
        break;
      }
      if (t >= ini) active = s;
    }
    if (active && active !== state.lastActiveSeg) {
      if (state.lastActiveSeg) state.lastActiveSeg.classList.remove('seg-ativo');
      active.classList.add('seg-ativo');
      active.scrollIntoView({ behavior: 'smooth', block: 'center' });
      state.lastActiveSeg = active;
    }
  });

  btnOpenSync.addEventListener('click', async () => {
    if (!state.currentStem) return;
    switchTab('leitor');
    const sel = document.getElementById('sync-lesson-select');
    sel.value = state.currentStem;
    await loadSyncLesson(state.currentStem);
  });

  document.getElementById('sync-lesson-select').addEventListener('change', (e) => loadSyncLesson(e.target.value));
  document.getElementById('sync-filter-input').addEventListener('input', applySyncFilter);
  document.getElementById('summary-lesson-select').addEventListener('change', (e) => loadSummary(e.target.value));
  document.getElementById('txt-lesson-select').addEventListener('change', (e) => loadTxt(e.target.value));
  document.getElementById('txt-mode-select').addEventListener('change', () => loadTxt(document.getElementById('txt-lesson-select').value));

  document.getElementById('btn-copy-txt').addEventListener('click', async () => {
    const txt = document.getElementById('txt-content').value;
    if (txt) await navigator.clipboard.writeText(txt);
  });

  document.getElementById('btn-regenerate-summary').addEventListener('click', async () => {
    const stem = document.getElementById('summary-lesson-select').value;
    if (!stem) return;
    await fetch(`/api/lessons/${encodeURIComponent(stem)}/summarize`, { method: 'POST' });
    await loadSummary(stem);
  });

  document.getElementById('prefs-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const label = document.getElementById('speaker-label-input').value.trim();
    const resp = await fetch('/api/me/preferences', {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ dominant_speaker_label: label }),
    });
    const fb = document.getElementById('prefs-feedback');
    fb.textContent = resp.ok ? 'Preferências salvas.' : 'Erro ao salvar preferências.';
  });

  document.getElementById('btn-refresh-logs').addEventListener('click', loadAdminPanel);

  (async () => {
    await loadMe();
    await loadLessons();
    connectSse();
  })();
})();
