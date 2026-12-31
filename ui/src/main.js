import './style.css'
import {act, login, request, subscribe} from './api.js'
import {btn, empty, esc, number} from './components.js'
import {confirmAction, mapping, wizard} from './forms.js'
import {content, navigation} from './views.js'

// A DSM desktop opened before build 8 may still own the old two-child wrapper.
const frame = window.frameElement
const legacyLink = frame?.previousElementSibling
if (frame?.title === 'TwinSync' && legacyLink?.matches('a[target="_blank"]') &&
    legacyLink.textContent.trim() === 'Open in browser' &&
    ['/twinsync/', '/webman/3rdparty/TwinSync/launch.cgi'].includes(legacyLink.getAttribute('href'))) {
  legacyLink.remove()
}

let messageTimer
function notify(text) {
  const message = document.querySelector('#message')
  message.textContent = text
  clearTimeout(messageTimer)
  messageTimer = setTimeout(() => { message.textContent = '' }, 6000)
}

const pageSize = 50
const fresh = () => ({
  scope: 'home', root: '', tab: 'status', queue: '', offset: 0, limit: pageSize,
  selected: new Set(), all: false,
})

// Retain focus, scroll positions and decoded thumbnails during live progress updates.
function update(node, html) {
  const template = document.createElement('template')
  template.innerHTML = html
  function reconcile(parent, next) {
    while (parent.childNodes.length > next.childNodes.length) parent.lastChild.remove()
    Array.from(next.childNodes).forEach((child, i) => {
      const old = parent.childNodes[i]
      if (!old) return parent.append(child)
      if (old.isEqualNode(child)) return
      // Changing the highlighted row must not disconnect its decoded thumbnail.
      if (old.classList?.contains('conflict-row') && child.classList?.contains('conflict-row')) {
        old.className = child.className
      }
      if (old.nodeName !== child.nodeName || old.nodeType !== Node.ELEMENT_NODE ||
          old.getAttributeNames().length !== child.getAttributeNames().length ||
          old.getAttributeNames().some(a => old.getAttribute(a) !== child.getAttribute(a))) {
        old.replaceWith(child)
      } else if (old.nodeName === 'TEXTAREA' && old.value === old.defaultValue) {
        old.replaceWith(child)
      } else if (!['FILE-PREVIEW','PAGE-CONTROLS','TEXTAREA'].includes(old.nodeName)) {
        reconcile(old,child)
      }
    })
  }
  reconcile(node,template.content)
}

class PhotoSync extends HTMLElement {
  view = fresh()
  generation = 0

  connectedCallback() {
    this.addEventListener('click', event => {
      const button = event.target.closest('[data-action]')
      if (button) this.clickAction(button.dataset)
    })
    this.addEventListener('submit', async event => {
      if (event.target.id !== 'ignore') return
      event.preventDefault()
      const ignore = event.target.elements.ignore.value.split(/\r?\n/).map(s => s.trim()).filter(Boolean)
      confirmAction('Save ignore patterns?', 'These rules apply to every mapped folder on both NAS.', 'Save',
        () => this.change('ignore', {ignore}))
    })
    this.open()
  }

  async open() {
    try {
      await login()
      await this.load()
    } catch (e) { this.failure(e) }
  }

  failure(error) {
    this.unsubscribe?.()
    const denied = error.status === 401 || error.status === 403
    this.innerHTML = `<div class="center">${empty(denied ? 'Sign in through DSM' : 'Cannot load TwinSync',
      denied ? 'Open TwinSync again from the DSM menu with an administrator account.' : error.message, 'CloudOff')}
      ${btn('retry','Retry','RefreshCw')}</div>`
  }

  query() {
    const {root, queue, offset, limit} = this.view
    return {root, queue, offset, limit}
  }

  async load(offset = this.view.offset) {
    this.unsubscribe?.()
    const version = ++this.generation
    if (this.view.scope === 'logs') return
    const {root, ...query} = this.query()
    query.offset = offset
    const refreshing = query.queue === 'conflicts' && this.view.list?.items.length && !!this.querySelector('main')
    if (refreshing) {
      this.view.refreshing = true
      this.view.retryOffset = null
      this.render()
    }
    const scope = root || (this.view.scope === 'trash' ? 'settings' : this.view.scope)
    try {
      const [state, result] = await Promise.all([
        request('state'),
        query.queue ? request('list', {query: {root, ...query}}).catch(error => ({error})) : null,
      ])
      if (version !== this.generation) return
      if (result?.error && (refreshing || result.error.status === 401)) throw result.error
      if (refreshing && offset && offset >= result.total) return this.load(0)
      this.view.refreshing = false
      this.view.retryOffset = null
      if (offset !== this.view.offset) {
        this.view.offset = offset
        this.view.current = null
        this.querySelector('.conflict-list')?.scrollTo(0,0)
      }
      this.view.error = result?.error?.message
      this.receive({state,list:result?.error ? null : result})
      if (version !== this.generation) return
      this.unsubscribe = subscribe({scope, ...query}, data => {
        if (version === this.generation) this.receive(data)
      }, () => {
        const banner = this.querySelector('#connection')
        if (banner) banner.textContent = 'Live updates paused. Showing the last snapshot while reconnecting…'
      })
    } catch (error) {
      if (version !== this.generation) return
      if (!refreshing || [401,403].includes(error.status)) return this.failure(error)
      this.view.refreshing = false
      this.view.retryOffset = offset
      this.render()
      notify(`Could not refresh conflicts. ${error.message}`)
    }
  }

  receive({state,list}) {
    this.state = state
    if (!state.paired) {
      if (!this.querySelector('.wizard')) wizard(this, state, () => this.load())
      return
    }
    if (list) {
      this.view.error = null
      if (this.view.offset && this.view.offset >= list.total) return this.page(0)
      this.view.list = list
    }
    if (!this.querySelector('main')) {
      this.innerHTML = '<aside></aside><main><div id="connection" role="status"></div><article></article></main>'
    }
    this.querySelector('#connection').textContent = !state.online ?
      `${state.peer} is offline. Remote counts may be outdated. Changes will resume when connected.` : ''
    this.render()
  }

  render() {
    update(this.querySelector('aside'),navigation(this.state,this.view))
    update(this.querySelector('article'),content(this.state,this.view))
  }

  go(options) {
    if (options.queue === 'conflicts' && this.view.queue === 'conflicts' &&
        (options.root || '') === this.view.root && options.scope === this.view.scope) {
      return this.load()
    }
    this.view = {...fresh(), ...options}
    this.querySelector('article').replaceChildren()
    this.querySelector('main').scrollTop = 0
    this.render()
    this.load()
  }

  page(offset) {
    if (this.view.queue === 'conflicts') return this.load(offset)
    this.go({...this.view, list: null, current: null, offset})
  }

  async change(action, values) {
    const result = await act(action,values)
    if (result?.ignorePending) {
      notify('Patterns saved. They will apply after active work finishes.')
      return
    }
    notify('Changes submitted.')
    if (action === 'root') return this.go({})
    await this.load()
  }

  resolve(id, choice) {
    const view = this.view
    const ids = view.selected.size ? [...view.selected] : [id]
    const count = view.all ? view.list.total : ids.length
    const label = {local:'Keep local',remote:'Keep remote',both:'Keep both'}[choice]
    const effect = choice === 'both' ?
      'Preserve both versions with a suffix, or keep the surviving copy if the other was deleted.' :
      `Use the version on ${choice === 'local' ? this.state.name : this.state.peer}. If it was deleted, the other copy will also be deleted.`
    const query = this.query()
    confirmAction(`${label} for ${number(count)} ${count === 1 ? 'conflict' : 'conflicts'}?`, effect, label, async () => {
      if (view.all) {
        ids.length = 0
        while (ids.length < count) {
          const page = await request('list',{query: {...query, offset:ids.length, limit:1000}})
          if (page.total !== count || !page.items.length) throw new Error('Conflicts changed. Review the list and try again.')
          ids.push(...page.items.map(item => item.id))
        }
        if (new Set(ids).size !== count) throw new Error('Conflicts changed. Review the list and try again.')
      }
      let sent = 0
      try {
        while (sent < ids.length) {
          const batch = ids.slice(sent,sent+1000)
          await act('resolve',{ids:batch,choice})
          sent += batch.length
        }
      } catch (e) {
        if (sent) {
          view.selected.clear()
          view.all = false
          this.page(0)
          document.querySelector('dialog').close()
          notify(`${number(sent)} decisions submitted. Review the remaining conflicts. ${e.message}`)
          return
        }
        throw e
      }
      notify(`${number(sent)} decisions submitted.`)
      view.selected.clear()
      view.all = false
      this.load(0)
    })
  }

  clickAction({action,root,queue,tab,id,choice}) {
    const v = this.view
    const state = this.state
    const current = state?.roots.find(r => r.id === v.root)
    const item = v.list?.items.find(i => i.id === id)
    switch (action) {
      case 'retry': return this.open()
      case 'retry-conflicts': return this.load(v.retryOffset)
      case 'home': case 'settings': case 'logs': return this.go({scope:action})
      case 'trash': case 'conflicts': return this.go({scope:action,queue:action})
      case 'root-conflicts': return this.go({scope:'folder',root:v.root,tab:'queues',queue:'conflicts'})
      case 'folder': return this.go({scope:'folder',root})
      case 'back': return this.go({scope:'folder',root:v.root,tab:'queues'})
      case 'tab': return this.go({scope:'folder',root:v.root,tab,queue:tab === 'syncing' ? 'sync' : ''})
      case 'detail': return this.go({scope:'folder',root,tab:'queues',queue})
      case 'next': return this.page(v.offset+v.limit)
      case 'prev': return this.page(Math.max(0,v.offset-v.limit))
      case 'inspect': v.current = id; return this.render()
      case 'select':
        if (v.all) {
          v.all = false
          v.selected = new Set(v.list.items.map(i => i.id))
        }
        if (v.selected.has(id)) v.selected.delete(id)
        else v.selected.add(id)
        return this.render()
      case 'all': v.all = !v.all; v.selected.clear(); return this.render()
      case 'resolve': return this.resolve(id,choice)
      case 'add': case 'edit': return mapping(state,action === 'edit' ? current : null, data => this.change('root',data))
      case 'pause': case 'resume': case 'scan':
        return this.change(action,{root:v.root}).catch(e => notify(e.message))
      case 'verify': return confirmAction('Verify all files?',`Rehash files under ${current.local} and ${current.remote}.`, 'Verify',
        () => this.change('verify',{root:v.root}))
      case 'handover': return confirmAction('Transfer coordinator role?',`${state.peer} will control all mappings, rules and queues. Keep both NAS online until this finishes.`, 'Transfer',
        () => this.change('handover'))
      case 'restart': case 'remove': return confirmAction(action === 'remove' ? 'Remove queued work?' : 'Restart this queue?',
        `Applies to the ${v.queue} queue for ${current.local}. Files and unresolved conflicts will not be erased.`,
        action === 'remove' ? 'Remove work' : 'Restart', () => this.change(action,{root:v.root,queue:v.queue}),action === 'remove')
      case 'restore': case 'purge': return confirmAction(action === 'purge' ? 'Permanently purge copy?' : 'Restore this copy?',
        action === 'purge' ? `${item.path} will no longer be recoverable.` : `Restore ${item.path} to its original location.`,
        action === 'purge' ? 'Purge' : 'Restore', () => this.change(action,{root:item.root,id}),action === 'purge')
    }
  }
}
customElements.define('photo-sync', PhotoSync)
