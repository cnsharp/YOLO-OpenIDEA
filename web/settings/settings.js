/* Custom YOLO settings tab — pure Global (no IDE Project scope), IntelliJ-style.
 * Schema + values come from Rust; edits are sent back and stored in the global
 * settings.v1 blob. Uses the web-tab openidea.postMessage/onMessage channel. */
(() => {
  'use strict';

  const GROUP_ORDER = ['Launch', 'Agents', 'Terminal'];
  let schema = { properties: {} };
  let model = {};
  let installedSet = new Set(); // lowercase commands available on this machine
  let BUILTIN_IDS = new Set(); // bundled agents — their icons are read-only
  let pendingIcon = null; // { key, index } — row awaiting a locally-picked icon

  const post = (obj) => openidea.postMessage(JSON.stringify(obj));
  const status = (text) => { document.getElementById('status').textContent = text || ''; };

  function applyTheme(theme) {
    const vars = (theme && theme.vars) || {};
    for (const [k, v] of Object.entries(vars)) {
      if (v) document.body.style.setProperty(k, v);
    }
    document.body.classList.toggle('vscode-dark', !!(theme && theme.dark));
  }

  // ---- field shell: IntelliJ style = label in the left column, control right
  function makeFieldShell(def, isCheckbox) {
    const wrap = document.createElement('div');
    wrap.className = 'field' + (isCheckbox ? ' checkbox' : '');
    const lbl = document.createElement('div');
    lbl.className = 'lbl';
    lbl.textContent = (def.title || '') + ':';
    const ctl = document.createElement('div');
    ctl.className = 'ctl';
    wrap.append(lbl, ctl);
    return { wrap, lbl, ctl };
  }

  function addDescription(ctl, def) {
    if (!def.description) return;
    const d = document.createElement('div');
    d.className = 'desc';
    d.textContent = def.description;
    ctl.appendChild(d);
  }

  // Detect installed monospace fonts via canvas width comparison (webview has
  // no native font-list API). Ported from OpenIDEA's candidate-font detector.
  const FONT_CANDIDATES = [
    "JetBrains Mono", "SF Mono", "Menlo", "Monaco", "Fira Code", "Fira Mono",
    "Source Code Pro", "Cascadia Code", "Cascadia Mono", "IBM Plex Mono", "Hack",
    "Inconsolata", "Roboto Mono", "Ubuntu Mono", "DejaVu Sans Mono", "Consolas",
    "Courier New", "PT Mono", "Andale Mono", "Victor Mono", "Iosevka",
    "Sarasa Mono SC", "Noto Sans Mono", "Noto Sans Mono CJK SC",
  ];
  function detectMonoFonts() {
    try {
      const canvas = document.createElement('canvas');
      const ctx = canvas.getContext('2d');
      if (!ctx) return [];
      const width = (font, text) => { ctx.font = `32px ${font}`; return ctx.measureText(text).width; };
      const quote = (n) => '"' + n.trim().replace(/["\\]/g, '\\$&') + '"';
      const sample = 'mmmmmmmmmmlli1WQ@';
      const out = [];
      for (const name of FONT_CANDIDATES) {
        const present = ['monospace', 'serif', 'sans-serif'].some((base) => {
          const m = width(`${quote(name)}, ${base}`, sample);
          const b = width(base, sample);
          return Number.isFinite(m) && Number.isFinite(b) && m !== b;
        });
        if (!present) continue;
        const narrow = width(`${quote(name)}, monospace`, 'iiiiiiiiii');
        const wide = width(`${quote(name)}, monospace`, 'WWWWWWWWWW');
        if (Number.isFinite(narrow) && Number.isFinite(wide) && Math.abs(narrow - wide) < 0.5) out.push(name);
      }
      canvas.remove();
      return out;
    } catch { return []; }
  }

  // ---- field renderers -----------------------------------------------------
  function renderBool(key, def) {
    const { wrap, lbl, ctl } = makeFieldShell(def, false);
    lbl.textContent = ''; // checkbox: label follows the box
    const box = document.createElement('input');
    box.type = 'checkbox';
    box.checked = !!model[key];
    box.addEventListener('change', () => { model[key] = box.checked; });
    const lab = document.createElement('label');
    lab.appendChild(box);
    lab.appendChild(document.createTextNode(' ' + (def.title || key)));
    ctl.appendChild(lab);
    addDescription(ctl, def);
    return wrap;
  }

  function renderText(key, def, type) {
    const { wrap, ctl } = makeFieldShell(def, false);
    const input = document.createElement('input');
    input.type = type || 'text';
    input.value = model[key] == null ? '' : String(model[key]);
    if (type === 'number') {
      input.min = def.minimum != null ? def.minimum : '1';
      input.max = def.maximum != null ? def.maximum : '200';
    }
    input.addEventListener('input', () => {
      model[key] = type === 'number' ? Number(input.value) : input.value;
    });
    ctl.appendChild(input);
    addDescription(ctl, def);
    return wrap;
  }

  function renderFont(key, def) {
    const { wrap, ctl } = makeFieldShell(def, false);
    const sel = document.createElement('select');
    const fonts = detectMonoFonts();
    const current = model[key] == null ? '' : String(model[key]);
    // Always include a "default" option and the current value (even if not detected).
    const opts = [''];
    if (current && !opts.includes(current)) opts.push(current);
    fonts.forEach((f) => { if (!opts.includes(f)) opts.push(f); });
    opts.forEach((f) => {
      const o = document.createElement('option');
      o.value = f;
      o.textContent = f || 'Default (built-in monospace)';
      sel.appendChild(o);
    });
    sel.value = current;
    sel.addEventListener('change', () => { model[key] = sel.value; });
    ctl.appendChild(sel);
    addDescription(ctl, def);
    return wrap;
  }

  function renderColor(key, def) {
    const { wrap, ctl } = makeFieldShell(def, false);
    const row = document.createElement('div');
    row.className = 'color-row';
    const swatch = document.createElement('input');
    swatch.type = 'color';
    const text = document.createElement('input');
    text.type = 'text';
    const normalize = (v) => /^#[0-9a-fA-F]{6}$/.test(v) ? v : '#1E64B4';
    const current = model[key] == null ? (def.default || '#1E64B4') : String(model[key]);
    swatch.value = normalize(current);
    text.value = current;
    swatch.addEventListener('input', () => { model[key] = swatch.value; text.value = swatch.value; });
    text.addEventListener('input', () => {
      model[key] = text.value;
      if (/^#[0-9a-fA-F]{6}$/.test(text.value)) swatch.value = text.value;
    });
    row.append(swatch, text);
    ctl.appendChild(row);
    addDescription(ctl, def);
    return wrap;
  }

  function renderStringRows(key, def) {
    const { wrap, ctl } = makeFieldShell(def, false);
    const rowsWrap = document.createElement('div');
    rowsWrap.className = 'rows-wrap';
    const table = document.createElement('table');
    table.className = 'rows-table';
    const tbody = document.createElement('tbody');
    const rows = Array.isArray(model[key]) ? model[key] : [];
    rows.forEach((val, i) => {
      const tr = document.createElement('tr');
      const td = document.createElement('td');
      const input = document.createElement('input');
      input.type = 'text';
      input.value = val == null ? '' : String(val);
      input.addEventListener('input', () => { model[key][i] = input.value; });
      td.appendChild(input);
      const tdDel = document.createElement('td');
      const del = document.createElement('button');
      del.className = 'del';
      del.textContent = '✕';
      del.addEventListener('click', () => { model[key].splice(i, 1); render(); });
      tdDel.appendChild(del);
      tr.append(td, tdDel);
      tbody.appendChild(tr);
    });
    table.appendChild(tbody);
    rowsWrap.appendChild(table);
    const buttons = document.createElement('div');
    buttons.className = 'row-buttons';
    const add = document.createElement('button');
    add.textContent = 'Add';
    add.addEventListener('click', () => { model[key].push(''); render(); });
    buttons.appendChild(add);
    rowsWrap.appendChild(buttons);
    ctl.appendChild(rowsWrap);
    addDescription(ctl, def);
    return wrap;
  }

  // Resolve an icon path to a URL usable from web/settings/. Bundled paths are
  // stored relative to web/ (e.g. "agents/claude.png"), so prefix "../".
  function iconSrc(p) {
    if (!p) return '';
    const s = String(p);
    if (/^(https?:\/\/|data:)/i.test(s)) return s;
    if (s.startsWith('/')) return 'file://' + s;
    return '../' + s;
  }

  function renderGrid(key, def) {
    const { wrap, ctl } = makeFieldShell(def, false);
    const props = def.items.properties || {};
    let keys = Object.keys(props);
    // Honour an explicit column order (IntelliJ layout); serde_json sorts keys
    // alphabetically, so the schema's authored order doesn't survive the round trip.
    if (Array.isArray(def.order)) {
      const rank = new Map(def.order.map((k, i) => [k, i]));
      keys = keys.sort((a, b) => (rank.has(a) ? rank.get(a) : 999) - (rank.has(b) ? rank.get(b) : 999));
    }
    const cols = keys.map((k) => ({ key: k, title: props[k].title || k }));
    const rowsWrap = document.createElement('div');
    rowsWrap.className = 'rows-wrap';
    const table = document.createElement('table');
    table.className = 'rows-table';
    const thead = document.createElement('thead');
    const htr = document.createElement('tr');
    cols.forEach((c) => {
      const th = document.createElement('th');
      th.textContent = c.title;
      htr.appendChild(th);
    });
    htr.appendChild(document.createElement('th'));
    thead.appendChild(htr);
    table.appendChild(thead);
    const tbody = document.createElement('tbody');
    tbody.addEventListener('input', (e) => {
      const t = e.target;
      if (t.tagName !== 'INPUT' || t.dataset.key == null) return;
      const r = Number(t.dataset.row);
      if (model[key] && model[key][r]) model[key][r][t.dataset.key] = t.value;
    });
    const rows = Array.isArray(model[key]) ? model[key] : [];
    rows.forEach((row, i) => {
      const tr = document.createElement('tr');
      // Grey out agents whose command isn't installed on this machine.
      const cmd = String(row.command || '').toLowerCase();
      if (cmd && installedSet.size && !installedSet.has(cmd)) tr.classList.add('agent-unavailable');
      cols.forEach((c) => {
        const td = document.createElement('td');
        const input = document.createElement('input');
        input.type = 'text';
        input.dataset.key = c.key;
        input.dataset.row = String(i);
        input.value = row[c.key] == null ? '' : String(row[c.key]);
        if (c.key === 'iconPath') {
          // Show only the icon thumbnail (like the panel) — no URL text.
          // Only custom agents (not bundled) may pick a local icon.
          const custom = !BUILTIN_IDS.has(String(row.id || ''));
          const cell = document.createElement('div');
          cell.className = 'icon-cell' + (custom ? ' icon-pickable' : '');
          cell.title = custom ? 'Click to choose icon' : '';
          const img = document.createElement('img');
          img.className = 'grid-icon';
          img.alt = '';
          const ph = document.createElement('span');
          ph.className = 'grid-icon-ph';
          ph.textContent = '⚡';
          const src = iconSrc(input.value);
          if (src) {
            img.src = src;
            img.addEventListener('error', () => { img.style.display = 'none'; ph.style.display = 'inline'; });
          } else {
            img.style.display = 'none';
            ph.style.display = 'inline';
          }
          cell.append(img, ph);
          if (custom) {
            cell.addEventListener('click', () => {
              pendingIcon = { key, index: i };
              status('Choose an image file…');
              post({ op: 'pickIcon' });
            });
          }
          td.appendChild(cell);
        } else {
          td.appendChild(input);
        }
        tr.appendChild(td);
      });
      const tdDel = document.createElement('td');
      const del = document.createElement('button');
      del.className = 'del';
      del.textContent = '✕';
      del.dataset.delRow = String(i);
      tdDel.appendChild(del);
      tr.appendChild(tdDel);
      tbody.appendChild(tr);
    });
    tbody.addEventListener('click', (e) => {
      const t = e.target;
      if (t.tagName === 'BUTTON' && t.dataset.delRow != null) {
        model[key].splice(Number(t.dataset.delRow), 1);
        render();
      }
    });
    table.appendChild(tbody);
    rowsWrap.appendChild(table);
    const buttons = document.createElement('div');
    buttons.className = 'row-buttons';
    const add = document.createElement('button');
    add.textContent = 'Add row';
    add.addEventListener('click', () => {
      model[key].push(Object.fromEntries(cols.map((c) => [c.key, ''])));
      render();
    });
    buttons.appendChild(add);
    rowsWrap.appendChild(buttons);
    ctl.appendChild(rowsWrap);
    addDescription(ctl, def);
    return wrap;
  }

  function makeField(key) {
    const def = schema.properties[key] || {};
    if (def.type === 'boolean') return renderBool(key, def);
    if (def.presentation === 'color') return renderColor(key, def);
    if (def.presentation === 'font') return renderFont(key, def);
    if (def.type === 'integer' || def.type === 'number') return renderText(key, def, 'number');
    if (def.type === 'array' && def.items && def.items.type === 'object') return renderGrid(key, def);
    if (def.type === 'array') return renderStringRows(key, def);
    return renderText(key, def, 'text');
  }

  function render() {
    const root = document.getElementById('groups');
    root.replaceChildren();
    const groups = {};
    for (const [key, def] of Object.entries(schema.properties)) {
      const g = def.group || 'Other';
      (groups[g] || (groups[g] = [])).push(key);
    }
    const names = Object.keys(groups).sort((a, b) => {
      const ia = GROUP_ORDER.indexOf(a), ib = GROUP_ORDER.indexOf(b);
      return (ia < 0 ? 999 : ia) - (ib < 0 ? 999 : ib);
    });
    for (const g of names) {
      const sec = document.createElement('div');
      sec.className = 'group';
      const h = document.createElement('h2');
      h.appendChild(document.createTextNode(g + ':'));
      const help = document.createElement('span');
      help.className = 'help';
      help.textContent = 'i';
      h.appendChild(help);
      sec.appendChild(h);
      groups[g].forEach((key) => sec.appendChild(makeField(key)));
      root.appendChild(sec);
    }
  }

  // ---- messages ------------------------------------------------------------
  openidea.onMessage((text) => {
    let m;
    try { m = JSON.parse(text); } catch { return; }
    if (m.op === 'settingsLoaded') {
      schema = m.schema || { properties: {} };
      model = Object.assign({}, m.values || {});
      installedSet = new Set((Array.isArray(m.installed) ? m.installed : []).map((c) => String(c).toLowerCase()));
      // Prefill the single agents table from the bundled catalog (same data the
      // panel uses), then overlay saved rows by id, then append custom rows.
      // This makes deletion of a bundled row a "reset to default" on reload.
      if (schema.properties.agents) {
        const bundled = (window.__YOLO_DATA__?.agents || []).map((a) => ({
          id: a.id || '', displayName: a.displayName || a.id || '', command: a.command || '',
          baseArgs: a.baseArgs || '', skipFlag: a.skipFlag || '', resumeFlag: a.resumeFlag || '',
          iconPath: a.iconUri || '',
        }));
        const saved = Array.isArray(model.agents) ? model.agents : [];
        const savedById = new Map();
        saved.forEach((r) => { if (r && r.id) savedById.set(r.id, r); });
        BUILTIN_IDS = new Set(bundled.map((b) => b.id));
        const rows = bundled.map((b) => savedById.has(b.id) ? { ...b, ...savedById.get(b.id) } : b);
        saved.forEach((r) => { if (r && r.id && !BUILTIN_IDS.has(r.id)) rows.push(r); });
        model.agents = rows;
      }
      for (const [key, def] of Object.entries(schema.properties)) {
        if (model[key] == null) model[key] = def.default;
      }
      render();
      status('');
    } else if (m.op === 'settingsSaved') {
      status(m.ok ? 'Saved' : ('Save failed: ' + (m.message || 'unknown')));
    } else if (m.op === 'settingsResetDone') {
      status('Reverted');
      // write-then-read in one call is unreliable → re-load in a fresh message
      post({ op: 'settingsLoad' });
    } else if (m.op === 'iconPicked') {
      if (m.ok && m.dataUrl && pendingIcon) {
        if (model[pendingIcon.key] && model[pendingIcon.key][pendingIcon.index]) {
          model[pendingIcon.key][pendingIcon.index].iconPath = m.dataUrl;
          render();
          status('Icon set');
        }
      } else if (!m.cancelled) {
        status('Icon error: ' + (m.message || 'unknown'));
      } else {
        status('');
      }
      pendingIcon = null;
    }
  });

  document.getElementById('save').addEventListener('click', () => {
    status('Saving…');
    post({ op: 'settingsSave', values: model });
  });
  document.getElementById('revert').addEventListener('click', () => {
    status('Reverting…');
    post({ op: 'settingsReset' });
  });

  if (openidea.theme) applyTheme(openidea.theme);
  if (openidea.onThemeChange) openidea.onThemeChange(applyTheme);

  post({ op: 'settingsLoad' });
})();
