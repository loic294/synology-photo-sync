import {
  ArrowLeft, ArrowLeftRight, ArrowRight, Camera, Check, ChevronLeft, ChevronRight,
  CircleAlert, CircleCheck, CloudOff, CloudSync, Download, File, FileCheck, FileText, Files, Film, Folder,
  FolderCheck, FolderClock, FolderOpen, FolderSync, HardDrive, House, ListOrdered, Pause, Play, Plus, RefreshCw, RotateCcw,
  Settings, ShieldCheck, Trash2, X, createElement,
} from 'lucide'
import {request} from './api.js'

const icons = {ArrowLeft, ArrowLeftRight, ArrowRight, Camera, Check, ChevronLeft, ChevronRight,
  CircleAlert, CircleCheck, CloudOff, CloudSync, Download, File, FileCheck, FileText, Files, Film, Folder,
  FolderCheck, FolderClock, FolderOpen, FolderSync, HardDrive, House, ListOrdered, Pause, Play, Plus, RefreshCw, RotateCcw,
  Settings, ShieldCheck, Trash2, X}

export const icon = (name, size = 17) => createElement(icons[name], {
  width: size, height: size, 'aria-hidden': 'true',
}).outerHTML
export const esc = value => String(value ?? '').replace(/[&<>"']/g,
  c => ({'&':'&amp;', '<':'&lt;', '>':'&gt;', '"':'&quot;', "'":'&#39;'}[c]))
export const number = n => Number(n || 0).toLocaleString()
export const basename = path => path?.split('/').filter(Boolean).at(-1) || '/'
export function bytes(n) {
  if (n == null) return 'Unknown'
  const i = Math.min(5, Math.max(0, Math.floor(Math.log(n || 1) / Math.log(1024))))
  return `${(n / 1024 ** i).toLocaleString(undefined, {maximumFractionDigits: 2})} ${['B','KiB','MiB','GiB','TiB','PiB'][i]}`
}
export const queues = {
  folders: ['Folder scans', 'Folder'],
  files: ['File scans', 'Files'],
  check: ['File checks', 'FileCheck'],
  sync: ['Sync actions', 'ArrowLeftRight'],
  conflicts: ['Conflicts', 'CircleAlert'],
}
export const empty = (title, hint, glyph = 'CircleCheck') => `
  <div class="empty">${icon(glyph, 36)}<h3>${esc(title)}</h3><p>${esc(hint)}</p></div>`
export const btn = (action, label, glyph, style = '', attrs = '') => `
  <button type="button" data-action="${action}" class="btn ${style}" ${attrs}>
    ${glyph ? icon(glyph) : ''}${esc(label)}</button>`
export const meter = (done, total, label) => `
  <progress aria-label="${esc(label)}" max="${Math.max(1, total || 0)}" value="${done || 0}"></progress>`

class PageControls extends HTMLElement {
  connectedCallback() {
    const {offset, limit, total} = this.dataset
    this.innerHTML = `${number(+offset + 1)}–${number(Math.min(+offset + +limit, +total))} of ${number(total)}
      ${btn('prev', '', 'ChevronLeft', 'square', `aria-label="Previous page" ${+offset ? '' : 'disabled'}`)}
      ${btn('next', '', 'ChevronRight', 'square', `aria-label="Next page" ${+offset + +limit >= +total ? 'disabled' : ''}`)}`
  }
}
customElements.define('page-controls', PageControls)

class LogViewer extends HTMLElement {
  connectedCallback() {
    this.innerHTML = `<div class="heading"><h1>Logs</h1>
      <div class="toolbar">
        <label>Latest lines <select class="select">${[100,500,1000,5000].map(n =>
          `<option value="${n}">${number(n)}</option>`).join('')}</select></label>
        <button class="btn" type="button">${icon('RefreshCw')}Refresh</button>
        <button class="btn primary" type="button" disabled>${icon('Download')}Export</button>
      </div></div>
      <p role="status"></p>
      <pre tabindex="0" aria-label="Log entries" hidden></pre>
      <small>Logs may include file paths and network addresses. Review them before sharing.</small>`
    this.limit = this.querySelector('select')
    this.output = this.querySelector('pre')
    this.status = this.querySelector('[role=status]')
    const [refresh, download] = this.querySelectorAll('button')
    this.download = download
    refresh.onclick = this.limit.onchange = () => this.load()
    download.onclick = () => {
      const blob = new Blob([this.output.textContent], {type:'text/plain;charset=utf-8'})
      const link = document.createElement('a')
      link.href = URL.createObjectURL(blob)
      link.download = `TwinSync-${this.dataset.nas.replace(/[^\w.-]/g,'_')}-${this.timestamp}.txt`
      link.click()
      setTimeout(() => URL.revokeObjectURL(link.href), 1000)
    }
    this.load()
  }

  disconnectedCallback() { this.controller?.abort() }

  async load() {
    this.controller?.abort()
    this.controller = new AbortController()
    const {signal} = this.controller
    this.download.disabled = true
    this.output.hidden = true
    this.output.textContent = ''
    this.status.textContent = 'Loading logs…'
    try {
      const {text} = await request('log-view', {query:{limit:this.limit.value},signal})
      if (signal.aborted) return
      this.timestamp = new Date().toISOString().replace(/[:.]/g,'-')
      this.output.textContent = text
      this.output.hidden = !text
      this.download.disabled = !text
      const count = text.match(/\n/g)?.length || 0
      this.status.textContent = `${this.dataset.nas} · ${text ? `${number(count)} ${count === 1 ? 'line' : 'lines'} · Newest at bottom` : 'No log entries yet.'}`
      this.output.scrollTop = this.output.scrollHeight
    } catch (error) {
      if (!signal.aborted) this.status.textContent = `Could not load logs: ${error.message}`
    }
  }
}
customElements.define('log-viewer', LogViewer)

const observer = new IntersectionObserver(entries => {
  for (const {target, isIntersecting} of entries) {
    if (isIntersecting && target.isConnected) {
      observer.unobserve(target)
      target.load()
    }
  }
}, {rootMargin: '80px'})

// List and detail previews share one request and object URL while either is visible.
const previews = new Map()
class FilePreview extends HTMLElement {
  connectedCallback() {
    const {path, dir} = this.dataset
    this.video = /\.(mp4|mov|m4v|webm|mkv|avi)$/i.test(path)
    const photo = /\.(jpe?g|png|webp|gif|avif|heic|bmp|tiff?)$/i.test(path)
    this.innerHTML = icon(dir ? 'Folder' : this.video ? 'Film' : photo ? 'Camera' : 'File', 24)
    if (!dir && (photo || this.video)) {
      this.key = JSON.stringify(this.dataset)
      if (previews.has(this.key)) this.load()
      else observer.observe(this)
    }
  }
  async load() {
    const {root, path, side} = this.dataset
    let cached = previews.get(this.key)
    if (!cached) {
      const controller = new AbortController()
      cached = {controller, users:0}
      cached.ready = request('preview', {query:{root,path,side},signal:controller.signal}).then(blob => {
        if (!controller.signal.aborted) cached.url = URL.createObjectURL(blob)
      })
      previews.set(this.key,cached)
    }
    this.cached = cached
    cached.users++
    try {
      if (!cached.url) await cached.ready
      if (!this.isConnected || this.cached !== cached || !cached.url) return
      const media = document.createElement('img')
      media.alt = ''
      media.onload = () => {
        if (this.cached === cached) this.replaceChildren(media)
      }
      media.src = cached.url
      if (media.complete && media.naturalWidth) this.replaceChildren(media)
    } catch {
      // Unsupported formats, offline peers and canceled loads retain the file icon.
    }
  }
  disconnectedCallback() {
    observer.unobserve(this)
    const cached = this.cached
    this.cached = null
    if (cached && --cached.users === 0) {
      previews.delete(this.key)
      cached.controller.abort()
      if (cached.url) URL.revokeObjectURL(cached.url)
    }
  }
}
customElements.define('file-preview', FilePreview)
export function preview(item, side = item.local ? 'local' : 'remote') {
  const entry = item[side]
  return `<file-preview data-root="${esc(item.root)}" data-side="${side}"
    data-path="${esc(entry?.path || item.path)}" data-dir="${entry?.dir ? 'yes' : ''}"
    data-version="${esc(entry?.hash || entry?.modified)}" aria-hidden="true"></file-preview>`
}

export function comparison(item, side, name) {
  const entry = item[side], other = item[side === 'local' ? 'remote' : 'local']
  const date = t => t == null ? 'Unknown' : new Date(t).toLocaleString(undefined, {
    year: 'numeric', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit',
    second: '2-digit', fractionalSecondDigits: 3,
  })
  const fields = entry && [
    ['path', 'Path', entry.path], ['dir', 'Type', entry.dir ? 'Folder' : 'File'],
    ['size', 'Size', entry.dir ? '—' : `${bytes(entry.size)} (${number(entry.size)} bytes)`],
    ['created', 'Created', date(entry.created)], ['modified', 'Modified', date(entry.modified)],
    ['hash', 'BLAKE3', entry.hash || '—'],
  ]
  return `<section class="version">
    <h3>${icon('HardDrive')}${esc(name)} <small>${side === 'local' ? 'Local' : 'Remote'}</small>
      ${entry && other && !entry.dir && !other.dir && entry.size > other.size ? '<span class="badge">Larger</span>' : ''}
      ${entry?.modified != null && other?.modified != null && entry.modified > other.modified ? '<span class="badge">Newer</span>' : ''}
    </h3>
    ${entry ? `<div class="metadata">${preview(item, side)}<dl>
      ${fields.map(([key, label, value]) => `<dt>${label}</dt>
        <dd class="${entry[key] !== other?.[key] ? 'different' : ''}">${esc(value)}</dd>`).join('')}
      </dl></div>` : '<p>Not present on this NAS</p>'}
  </section>`
}
