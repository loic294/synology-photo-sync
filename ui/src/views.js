import {basename, btn, bytes, comparison, empty, esc, icon, meter, number, preview, queues} from './components.js'

const count = (roots, key) => roots.reduce((sum, root) => sum + root[key], 0)
const conflicts = roots => count(roots, 'conflicts')
const pending = root => root.syncing ?? Math.max(0,root.total - root.done)
const busyFolder = root => root.queues.some(q => q.name !== 'conflicts' && (q.active || q.total > q.done))
const folderIcon = root => root.conflicts || root.paused || root.queues.some(q => q.failed) ? 'FolderClock' :
  busyFolder(root) || pending(root) ? 'FolderSync' : 'FolderCheck'
const rootName = root => basename(root.local)
const disabled = condition => condition ? 'disabled' : ''
const rootID = root => `data-root="${esc(root.id)}"`
const nav = (active, action, label, glyph, attrs = '', suffix = '') => `
  <button data-action="${action}" ${active ? 'aria-current="page"' : ''} ${attrs}>
    ${glyph ? icon(glyph, 19) : ''}<span>${esc(label)}</span>${suffix}</button>`

export function navigation(state, view) {
  const {scope, root} = view
  const total = conflicts(state.roots)
  return `<div class="brand">${icon('CloudSync', 29)} TwinSync</div>
    <nav aria-label="Main">
      ${nav(scope === 'home', 'home', 'Home', 'House')}
      ${nav(scope === 'conflicts', 'conflicts', 'Conflicts', 'CircleAlert', '', total ? `<b>${number(total)}</b>` : '')}
      ${nav(scope === 'settings', 'settings', 'Settings', 'Settings')}
      ${nav(scope === 'trash', 'trash', 'Recovery', 'Trash2')}
      ${nav(scope === 'logs', 'logs', 'Logs', 'FileText')}
    </nav>
    <div class="folder-title"><h3>Shared folders</h3>
      ${state.coordinator && state.paired ? btn('add', '', 'Plus', 'square', 'aria-label="Add folder" title="Add folder"') : ''}</div>
    <nav aria-label="Folders">${state.roots.map(r =>
      nav(root === r.id, 'folder', rootName(r), folderIcon(r), `${rootID(r)} data-icon="${folderIcon(r)}" title="${esc(r.local)}"`,
        r.conflicts ? `<b>${number(r.conflicts)}</b>` : '')).join('')}</nav>
    <footer>${icon('HardDrive', 20)}<div>${esc(state.name)}<small>${state.coordinator ? 'Coordinator' : 'Replica'}</small></div></footer>`
}

function status(roots, state, scoped = false) {
  const done = count(roots, 'done'), total = count(roots, 'total')
  const syncing = roots.reduce((sum, root) => sum + pending(root), 0)
  const errors = conflicts(roots)
  const queues = roots.flatMap(r => r.queues)
  const active = queues.filter(q => q.active > 0).length
  const failed = queues.some(q => q.failed > 0)
  const paused = roots.some(r => r.paused)
  const busy = roots.some(r => !r.paused && busyFolder(r))
  const [glyph, label, tone] = scoped && paused ? ['Pause',active ? 'Pausing' : 'Paused','muted'] :
    !state.online ? ['CloudOff','Offline','muted'] :
    failed ? ['CircleAlert','Queue needs attention','warning'] :
    errors ? ['CircleAlert','Conflicts','warning'] :
    busy ? ['RefreshCw','Syncing','blue'] : paused ? ['Pause','Folders paused','muted'] : ['CircleCheck','Completed','success']
  const nas = (name, side, key) => `<div>${icon('HardDrive', 28)}<div><strong>${esc(name)}</strong>
    <small>${side} · ${number(count(roots, key))} files</small></div></div>`
  return `<section class="status-card" style="color:var(--${tone})">
    ${icon(glyph,48)}<div><strong>${label}</strong>
    <small>${number(done)} of ${number(total)} files synced · ${number(syncing)} remaining</small></div>
    ${syncing ? meter(done,total,'Sync progress') : ''}
  </section><section class="summary">
    <div class="connection">
      ${nas(state.name, 'Local', 'files')}
      <div class="bridge ${state.online ? 'connected' : 'offline'}">${icon(state.online ? 'ArrowLeftRight' : 'CloudOff', 23)}
        <strong>${state.online ? 'Connected' : 'Offline'}</strong></div>
      ${nas(state.peer, 'Remote', 'remoteFiles')}
    </div>
    <div class="totals">
      <div>${icon('CircleCheck')} Completed <b>${number(done)}</b></div>
      <div>${icon('RefreshCw')} Syncing <b>${number(syncing)}</b></div>
      <button data-action="${scoped ? 'root-conflicts' : 'conflicts'}">${icon('CircleAlert')} Conflicts <b>${number(errors)}</b></button>
    </div>
  </section>`
}

function queueRows(roots, activeOnly) {
  const rows = roots.flatMap(root => root.queues.filter(q => !activeOnly || q.active || q.total > q.done)
    .map(q => `<button class="queue-row" data-action="detail" ${rootID(root)} data-queue="${esc(q.name)}">
      ${icon(queues[q.name][1], 20)}<span>${queues[q.name][0]}${activeOnly ? `<small>${esc(rootName(root))}</small>` : ''}</span>
      ${meter(q.done, q.total, queues[q.name][0])}<span>${number(q.done)} / ${number(q.total)}</span>
      <span>${number(q.active)} active</span>${icon('ChevronRight')}</button>`)).join('')
  return `<section class="rows">${rows || empty('No active queues', 'New work will appear here automatically.')}</section>`
}

function home(state) {
  if (!state.roots.length) return `<h1>Home</h1>${status([], state)}
    ${empty('No shared folders', state.coordinator ? 'Map a folder on each NAS to begin syncing.' : 'Add a folder on the coordinator.', 'FolderSync')}
    ${state.coordinator ? `<div class="center">${btn('add','Add folder','Plus','primary')}</div>` : ''}`
  return `<h1>Home</h1>${status(state.roots, state)}
    <h2>Active queues</h2>${queueRows(state.roots, true)}
    <h2>Shared folders</h2><div class="cards">${state.roots.map(root => `
      <button class="folder-card" data-action="folder" ${rootID(root)}>
        <h3>${icon('FolderSync', 21)}${esc(rootName(root))}${icon('ChevronRight')}</h3>
        <small>${esc(root.local)} ↔ ${esc(root.remote)}</small>
        ${meter(root.done,root.total,'Sync progress')}
        <div>${root.paused ? 'Paused · ' : ''}${number(root.done)} completed · ${number(pending(root))} ${root.paused ? 'queued' : 'syncing'} · ${number(root.conflicts)} conflicts</div>
      </button>`).join('')}</div>`
}

function duration(seconds) {
  const s = Math.ceil(seconds)
  if (s < 60) return `${s}s`
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`
  return `${number(Math.floor(s / 3600))}h ${Math.floor(s / 60) % 60}m`
}

function transferSummary(state, root, view) {
  const transfer = view.list?.transfer
  const rate = state.online && !root.paused && pending(root) ? transfer?.bytesPerSecond || 0 : 0
  const remaining = transfer ? transfer.total - transfer.done : null
  if (!state.online || root.paused || !pending(root) || remaining === 0) {
    view.estimate = null
  } else if (rate && (!view.estimate || performance.now() >= view.estimate.refreshAt)) {
    view.estimate = {text:duration(remaining / rate), refreshAt:performance.now() + 15_000}
  }
  const eta = root.paused ? 'Paused' : !state.online ? 'Offline' : !pending(root) ? '—' :
    remaining === 0 ? 'Finishing…' : rate ? view.estimate.text : 'Estimating…'
  const done = transfer?.total ? transfer.done : root.done
  const total = transfer?.total || root.total
  const percent = total ? Math.min(100,Math.floor(100 * done / total)) : 0
  return `<section class="sync-summary" aria-label="Folder transfer progress">
    <div><strong>${number(root.done)} / ${number(root.total)} files</strong>
      <span>${transfer ? `${bytes(transfer.done)} / ${bytes(transfer.total)}` : 'Calculating size…'}</span>
      <strong>${percent}%</strong></div>
    ${meter(done,total,'Folder transfer progress')}
    <div><span title="Average over the last 5 seconds">${(rate * 8 / 1e6).toFixed(2)} Mbps</span>
      <span>Time remaining: ${eta}</span></div>
  </section>`
}

function folder(state, root, view) {
  const {tab, queue} = view
  const actions = state.coordinator ? `<div class="toolbar">
    ${btn('scan','Scan now','RefreshCw','',disabled(root.paused))}
    ${root.paused ? btn('resume','Restart','Play','primary') : btn('pause','Pause','Pause')}
  </div>` : ''
  let body
  if (tab === 'status') {
    body = `${status([root], state, true)}<h2>Active queues</h2>${queueRows([root],true)}`
  } else if (tab === 'settings') {
    body = `<section class="setting"><h2>Folder mapping</h2><dl>
      <dt>${esc(state.name)}</dt><dd>${esc(root.local)}</dd>
      <dt>${esc(state.peer)}</dt><dd>${esc(root.remote)}</dd>
      <dt>Schedule</dt><dd>Every ${number(root.hours)} hours</dd></dl>
      ${state.coordinator ? btn('edit','Edit mapping','FolderOpen','',disabled(root.paused)) : ''}</section>
      <section class="setting"><h2>Verify files</h2><p>Read every file again and compare its content hash across both NAS. This may take a while.</p>
      ${state.coordinator ? btn('verify','Verify all files','ShieldCheck','',disabled(root.paused)) : ''}</section>`
  } else if (tab === 'queues' && !queue) {
    body = queueRows([root],false)
  } else {
    const controls = state.coordinator && !root.paused && queue !== 'conflicts' ?
      btn('restart','Restart','RotateCcw') + btn('remove','Remove work','Trash2','danger') : ''
    body = tab === 'queues' ? `<div class="toolbar">${btn('back','Queues','ArrowLeft')}
      <h3>${queues[queue][0]}</h3><span class="push"></span>${controls}</div>` : transferSummary(state, root, view)
    if (queue === 'files' || queue === 'folders') body += '<p>Counts include files on both NAS. Each copy is counted once.</p>'
    body += list(state, view)
  }
  return `<div class="heading"><h1>${esc(rootName(root))}</h1>${actions}</div>
    ${root.paused && tab !== 'status' ? '<p role="status">Paused · Queued work and transfer progress are saved.</p>' : ''}
    <nav class="tabs" aria-label="Folder">${['status','syncing','queues','settings'].map(t =>
      nav(tab === t, 'tab', t[0].toUpperCase()+t.slice(1), null, `data-tab="${t}"`)).join('')}</nav>${body}`
}

function settings(state) {
  return `<h1>Settings</h1>
    <section class="setting"><h2>Connection</h2><dl>
      <dt>Local NAS</dt><dd>${esc(state.name)}</dd><dt>Remote NAS</dt><dd>${esc(state.peer)}</dd>
      ${state.address ? `<dt>Address</dt><dd>${esc(state.address)}</dd>` : ''}
      <dt>HTTPS port</dt><dd>${esc(state.port)}</dd>
      <dt>Coordinator</dt><dd>${esc(state.coordinator ? state.name : state.peer)}</dd></dl>
      ${state.coordinator ? `<p>Transfer control of folders, queues and rules to ${esc(state.peer)}. Both NAS must be online.</p>
        ${btn('handover','Transfer control','ArrowLeftRight','',disabled(!state.online))}` :
        '<p>Manage folders, queues and rules from the coordinator. You can resolve conflicts here.</p>'}</section>
    <section class="setting"><h2>Ignore patterns</h2><p>Enter one case-insensitive glob per line. Excluded files are not treated as deletions.</p>
      ${state.ignorePending ? '<p role="status">Patterns saved. Waiting for active work to finish before applying them.</p>' : ''}
      <form id="ignore"><textarea class="textarea" aria-label="Ignore patterns" rows="6" name="ignore" placeholder="*.tmp" ${disabled(!state.coordinator)}>${esc(state.ignore.join('\n'))}</textarea>
      ${state.coordinator ? `<button class="btn primary" ${disabled(state.ignorePending)}>Save patterns</button>` : ''}</form></section>`
}

function direction(state, view, item) {
  if (view.tab !== 'syncing' || item.sourceLocal == null) return ''
  return item.sourceLocal ? `${state.name} → ${state.peer}` : `${state.peer} → ${state.name}`
}

function rowProgress(item, view) {
  if (view.tab === 'syncing') {
    return `${meter(item.bytes,item.size,'Bytes transferred')}<small>${bytes(item.bytes)} / ${bytes(item.size)}</small>`
  }
  const sync = view.queue === 'sync'
  const directory = sync && (item.local ?? item.remote)?.dir
  const done = sync ? 0 : item.filesDone ?? 0
  const total = sync ? 1 : item.filesTotal
  const unit = directory ? 'folder' : total === 1 ? 'file' : 'files'
  if (total == null) {
    const label = done ? `${number(done)} ${done === 1 ? 'file' : 'files'} ${view.queue === 'folders' ? 'found' : 'processed'}` :
      item.status === 'running' ? 'Counting files…' : 'Not counted yet'
    return `<progress aria-label="File count pending"></progress><small>${label}</small>`
  }
  return `${meter(done,total,directory ? 'Folders processed' : 'Files processed')}<small>${number(done)} / ${number(total)} ${unit}</small>`
}

function list(state, view) {
  if (view.error) return `${empty('Unable to load this queue',view.error,'CloudOff')}${btn('retry','Retry','RefreshCw')}`
  const {items, total} = view.list || {}
  if (!items) return '<p role="status">Loading files…</p>'
  const conflict = view.queue === 'conflicts', trash = view.queue === 'trash'
  if (!total) return empty(conflict ? 'No conflicts' : trash ? 'Recovery is empty' : 'Queue is empty',
    conflict ? 'No files need your decision.' : trash ? 'Deleted and replaced files stored here can be restored.' : 'There is no work to display.')
  const pager = `<page-controls data-limit="${view.limit}" data-total="${total}" data-offset="${view.offset}"></page-controls>`
  if (conflict) {
    const item = items.find(i => i.id === view.current) || items[0]
    if (!item) return pager
    const count = view.all ? total : view.selected.size
    return `<div class="toolbar">
      <div class="conflict-selection">
        <label><input type="checkbox" data-action="all" ${view.all ? 'checked' : ''}> Select all ${number(total)}</label>
        ${view.refreshing ? '<span class="loading loading-spinner loading-sm" role="status" aria-label="Refreshing conflicts"></span>' : ''}
      </div>
      ${view.retryOffset != null ? btn('retry-conflicts','Retry refresh','RefreshCw') : ''}
      <strong>${count ? `${number(count)} selected` : ''}</strong>${pager}</div>
      <div class="split"><div class="conflict-list">
        ${items.map(i => `<div class="conflict-row ${item.id === i.id ? 'current' : ''}">
          <input type="checkbox" aria-label="Select ${esc(i.path)}" data-action="select" data-id="${esc(i.id)}" ${view.all || view.selected.has(i.id) ? 'checked' : ''}>
          <button data-action="inspect" data-id="${esc(i.id)}">${preview(i)}<span>${esc(basename(i.path))}<small>${esc(i.path)}</small></span></button>
        </div>`).join('')}</div>
        <div class="versions"><h2>${esc(item.path)}</h2><p>${esc(item.error || item.action)}</p>
          ${comparison(item,'local',state.name)}${comparison(item,'remote',state.peer)}
          <div class="decisions"><strong>${count ? `Resolve ${number(count)} selected` : 'Resolve this conflict'}</strong>
          ${['local','remote','both'].map((choice,i) => btn('resolve',['Keep local','Keep remote','Keep both'][i],
            null, '', `data-choice="${choice}" data-id="${esc(item.id)}" ${disabled(view.refreshing || view.retryOffset != null || !state.online || state.roots.some(r => r.id === item.root && r.paused))}`)).join('')}</div>
        </div></div>`
  }
  return `<div class="toolbar">${pager}</div><section class="rows">${items.map(item => `
    <div class="file-row">${trash ? icon('Trash2',22) : view.queue !== 'sync' ? icon('Folder',22) : preview(item)}<div class="file-info"><strong>${esc(item.path || '/')}</strong>
    <small>${trash ? `${esc(state.roots.find(r => r.id === item.root)?.local)}${item.modified == null ? '' : ` · Modified ${esc(new Date(item.modified).toLocaleString())}`}` :
      [item.action,item.status,direction(state,view,item)].filter(Boolean).map(esc).join(' · ')}</small>${item.error ? `<p class="error">${esc(item.error)}</p>` : ''}</div>
    ${trash ? `<span>${bytes(item.size)}</span>${btn('restore','Restore','RotateCcw','',`data-id="${esc(item.id)}"`)}
      ${btn('purge','Purge','Trash2','danger',`data-id="${esc(item.id)}"`)}` :
      `<div class="transfer">${rowProgress(item,view)}</div>`}
    </div>`).join('')}</section>`
}

export function content(state, view) {
  if (view.scope === 'logs') return `<log-viewer data-nas="${esc(state.name)}"></log-viewer>`
  if (view.scope === 'settings') return settings(state)
  if (view.scope === 'home') return home(state)
  if (view.scope === 'conflicts') return `<h1>Conflicts</h1>${list(state,view)}`
  if (view.scope === 'trash') return `<h1>Recovery</h1><p>Copies on ${esc(state.name)} remain here until you restore or permanently purge them. Other users and services may have access through DSM share permissions.</p>${list(state,view)}`
  const root = state.roots.find(r => r.id === view.root)
  return root ? folder(state, root, view) : empty('Folder unavailable', 'Choose another folder from the sidebar.', 'Folder')
}
