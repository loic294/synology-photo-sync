const api = new URL('./api/', location.href)
let token

export async function request(endpoint, {body, query, headers, signal} = {}) {
  const url = new URL(endpoint, api)
  if (query) url.search = new URLSearchParams(query)
  const response = await fetch(url, {
    method: body ? 'POST' : 'GET',
    headers: {
      ...(token && endpoint !== 'login' && {Authorization: `Bearer ${token}`}),
      ...(body && {'Content-Type': 'application/json'}),
      ...headers,
    },
    body: body && JSON.stringify(body),
    cache: 'no-store',
    signal,
  })
  if (!response.ok) {
    const data = await response.json().catch(() => null)
    const error = new Error(data?.error || `Request failed (${response.status})`)
    error.status = response.status
    throw error
  }
  if (endpoint === 'preview') return response.blob()
  if (response.status === 204) return {}
  return response.json()
}

async function dsmToken() {
  // DSM can reject Auth.token inside an HTTP 200 even for a valid desktop login.
  for (const path of [
    '/webapi/entry.cgi?api=SYNO.API.Auth&version=6&method=token',
    '/webman/login.cgi?enable_syno_token=yes',
  ]) {
    const response = await fetch(path, {
      cache: 'no-store', redirect: 'error', credentials: 'same-origin',
    })
    if (!response.ok) continue
    const result = await response.json()
    if (result.success === false || result.result === 'error') continue
    const csrf = result.SynoToken ?? result.data?.synotoken ?? result.data?.SynoToken
    if (typeof csrf === 'string' && csrf.trim()) return csrf
  }
  throw new Error('DSM did not issue a sign-in token. Sign in to DSM on this hostname and retry. (DSM-14)')
}

export async function login() {
  if (api.pathname === '/twinsync/api/') {
    const headers = {'X-TwinSync-Login':'1', 'X-Syno-Token':await dsmToken()}
    token = (await request('dsm-login', {body:{}, headers})).token
    return
  }
  const ticket = new URLSearchParams(location.hash.slice(1)).get('login')
  if (!ticket) return
  history.replaceState(null, '', location.pathname + location.search)
  token = (await request('login', {body: {token: ticket}})).token
}

export const act = (action, options) => request('action', {body: {action, ...options}})

export function subscribe(query, receive, disconnected) {
  let socket, timer, closed = false, delay = 1000
  function connect() {
    const url = new URL('ws', api)
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:'
    url.search = new URLSearchParams(query)
    socket = new WebSocket(url)
    socket.onopen = () => socket.send(token || '')
    socket.onmessage = event => {
      if (closed) return
      delay = 1000
      receive(JSON.parse(event.data))
    }
    socket.onclose = () => {
      if (closed) return
      disconnected()
      timer = setTimeout(connect, delay)
      delay = Math.min(delay * 2, 30000)
    }
  }
  connect()
  return () => {
    closed = true
    clearTimeout(timer)
    socket.close()
  }
}
