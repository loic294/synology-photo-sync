import {act, request} from './api.js'
import {btn, esc, icon} from './components.js'

const dialog = document.querySelector('dialog')
const input = (name, label, value, attrs = '') => `
  <label>${esc(label)}<input required class="input" name="${name}" value="${esc(value)}" ${attrs}></label>`
const submit = text => `<button class="btn primary">${esc(text)}</button>`

export function busy(form, work) {
  if (form.ariaBusy === 'true') return
  form.ariaBusy = 'true'
  const buttons = form.querySelectorAll('button:enabled')
  for (const b of buttons) b.disabled = true
  const error = form.querySelector('[role=alert]')
  error.textContent = ''
  return work().catch(e => { error.textContent = e.message }).finally(() => {
    for (const b of buttons) b.disabled = false
    form.ariaBusy = 'false'
  })
}

function modal(title, body, confirm, run, danger = false) {
  dialog.innerHTML = `<form><h2 id="dialog-title">${esc(title)}</h2>${body}
    <p role="alert"></p><div class="actions">${btn('cancel','Cancel')}
    <button class="btn ${danger ? 'destructive' : 'primary'}">${esc(confirm)}</button></div></form>`
  const form = dialog.querySelector('form')
  form.querySelector('[data-action=cancel]').onclick = () => dialog.close()
  dialog.oncancel = e => { if (form.ariaBusy === 'true') e.preventDefault() }
  form.onsubmit = e => {
    e.preventDefault()
    busy(form, async () => {
      await run(Object.fromEntries(new FormData(form)))
      dialog.close()
    })
  }
  dialog.showModal()
  return form
}

export const confirmAction = (title, text, confirm, run, danger) =>
  modal(title, `<p>${esc(text)}</p>`, confirm, run, danger)

export function mapping(state, root, save) {
  const field = (side, name) => `<div class="path-field">
    ${input(side, `${name} · ${side}`, root?.[side], 'placeholder="/volume1/photos"')}
    ${btn('browse','Browse','FolderOpen','',`data-side="${side}"`)}</div>`
  const form = modal(root ? 'Edit mapping' : 'Add shared folder', `
    <p>${root ? 'Changing paths starts a fresh comparison. No files are deleted by remapping.' :
      'Select one folder on each NAS. Changes will sync in both directions.'}</p>
    ${field('local',state.name)}${field('remote',state.peer)}
    <section class="browser" hidden></section>
    ${input('hours','Scan interval (hours)',root?.hours ?? 24,'type="number" min="1" max="87600" step="1"')}`,
    root ? 'Save mapping' : 'Add folder', values => {
      closeBrowser()
      return save({...values, id: root?.id, hours: Number(values.hours)})
    })
  const browser = form.querySelector('.browser')
  let generation = 0
  function closeBrowser() {
    generation++
    browser.hidden = true
  }
  form.oninput = () => {
    closeBrowser()
    form.querySelector('[role=alert]').textContent = ''
  }
  async function browse(side, path) {
    const current = ++generation
    form.querySelector('[role=alert]').textContent = ''
    browser.hidden = false
    browser.textContent = 'Loading folders…'
    try {
      const {paths, selectable = Boolean(path)} = await request('browse', {query: {side, path}})
      if (generation !== current) return
      browser.innerHTML = `<strong>${esc(side === 'local' ? state.name : state.peer)}: ${esc(path || 'Shared folders')}</strong>
        ${selectable ? btn('use','Use this folder','Check') : ''}
        ${path ? btn('up','All folders','ArrowLeft') : ''}
        ${paths.map(p => btn('open',p,'Folder','','data-path="'+esc(p)+'"')).join('') ||
          `<p>${path ? 'No subfolders.' : 'No accessible folders. Check shared folder permissions.'}</p>`}`
      browser.onclick = e => {
        const b = e.target.closest('button')
        if (!b) return
        if (b.dataset.action === 'use') {
          form.elements[side].value = path
          closeBrowser()
        } else browse(side, b.dataset.path || '')
      }
    } catch (e) {
      if (generation === current) browser.textContent = `${side === 'local' ? state.name : state.peer}: ${e.message}`
    }
  }
  for (const b of form.querySelectorAll('[data-side]')) b.onclick = () => browse(b.dataset.side, '')
}

function nasAddress(label, value = '') {
  return input('address',label,value,'type="url" pattern="[Hh][Tt][Tt][Pp][Ss]?://.+" placeholder="https://nas.example.com:8743"') +
    '<p>Enter a hostname or IP address with the TwinSync port. HTTP addresses are upgraded to HTTPS.</p>'
}

export function wizard(app, state, onPair, ticket = '', address = state.address || '', setup = !state.name) {
  app.innerHTML = `<div class="setup"><div class="brand">${icon('CloudSync',31)} TwinSync</div>
    <section class="wizard"><div class="steps">
      ${setup ? '<strong aria-current="step">1. This NAS</strong>' :
        '<button type="button" data-action="edit-setup">1. This NAS</button>'}
      ${icon('ChevronRight')}<strong ${setup ? '' : 'aria-current="step"'}>2. Pair devices</strong></div>
      ${setup ? `
        <h1>Set up this NAS</h1><p>Start here on both devices. Use the address the other NAS can reach.</p>
        <form id="setup">
          ${input('name','Device name',state.name,'placeholder="Studio NAS" maxlength="100"')}
          ${nasAddress('This NAS’s address',address)}
          ${input('port','Listening port',state.port || location.port || 8743,'type="number" min="1024" max="65535"')}
          <p>Include this port in the address. Restart the package after changing the listening port.</p>
          <p role="alert"></p>${submit('Continue')}</form>` : `
        <h1>Pair ${esc(state.name)}</h1>
        <p>Finish setup on the other NAS. Enter its token below, or share this device’s token with that NAS. Pair from one side only.</p>
        <div class="ticket">${ticket ? `<label>Single-use token<input class="input" readonly value="${esc(ticket)}"></label>
          <p>Keep this short-lived token private.</p>` : ''}
          ${btn('regenerate', ticket ? 'Generate a new token' : 'Get a pairing token','RefreshCw')}
          ${btn('retry','Check pairing status')}</div>
        <form id="pair">
          ${nasAddress('Other NAS’s address')}
          ${input('token','Other NAS’s token','','autocomplete="off" type="password"')}
          <label>Coordinator<select class="select" name="coordinator">
            <option value="true">This NAS (${esc(state.name)})</option><option value="false">Other NAS</option></select></label>
          <p>The coordinator manages mappings, schedules and queues.</p>
          <p role="alert"></p>
          <div class="actions">${btn('edit-setup','Back','ArrowLeft')}${submit('Pair devices')}</div></form>`}
    </section></div>`
  const form = app.querySelector('form')
  for (const button of app.querySelectorAll('[data-action=edit-setup], [data-action=regenerate]')) {
    button.onclick = () => {
      if (form.ariaBusy === 'true') return
      wizard(app, state, onPair, '', address, true)
      app.querySelector('#setup [name=name]').focus()
    }
  }
  const field = form.elements.address
  function normalizeAddress() {
    field.value = field.value.trim().replace(/^http:\/\//i,'https://')
  }
  field.onchange = () => {
    normalizeAddress()
    if (setup && field.validity.valid) form.elements.port.value = new URL(field.value).port || 443
  }
  form.onsubmit = e => {
    e.preventDefault()
    busy(form, async () => {
      normalizeAddress()
      const data = Object.fromEntries(new FormData(form))
      if (setup) {
        const {token} = await act('setup', {...data, port: Number(data.port)})
        wizard(app, {...state, ...data}, onPair, token, data.address)
      } else {
        await act('pair', {...data, coordinator: data.coordinator === 'true'})
        onPair()
      }
    })
  }
}
