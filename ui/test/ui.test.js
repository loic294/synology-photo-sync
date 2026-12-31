import {test, before, after} from 'node:test'
import assert from 'node:assert/strict'
import {readFile} from 'node:fs/promises'
import {chromium} from 'playwright'

let browser
before(async () => { browser = await chromium.launch() })
after(async () => { await browser.close() })

function fixture() {
  return {
    name:'Studio', peer:'Archive', online:true, paired:true, coordinator:true,
    port:8743, ignore:['*.tmp'],
    roots:[{
      id:'root-1', local:'/volume1/Photos', remote:'/volume1/Pictures', hours:24,
      files:1234, remoteFiles:1233, total:502, done:499, syncing:3, conflicts:1001,
      queues:['folders','files','check','sync','conflicts'].map(name => ({
        name, total: name === 'conflicts' ? 1001 : 10, done:0, active:name === 'sync' ? 2 : 0,
      })),
    }],
  }
}

function file(index) {
  const path = `2025/Preview <${index}>.jpg`
  const local = {path, dir:false, size:1024, modified:1700000000000, created:null, hash:'f'.repeat(64)}
  return {
    root:'root-1', path, id:String(index), local,
    remote:index === 1 ? null : {...local, modified:1700000100000, size:2048, hash:'e'.repeat(64)},
    action:'Copy', status:'Waiting', bytes:256, size:1024, filesDone:13, filesTotal:42,
  }
}

async function open(t, overrides = {}, width = 1200) {
  const state = {...fixture(),...overrides}
  const page = await browser.newPage({viewport:{width,height:850}})
  page.setDefaultTimeout(4000)
  const actions = [], requests = [], errors = [], subscriptions = []
  let socket
  page.on('pageerror',error => errors.push(error.message))
  t.after(async () => {
    await page.close()
    assert.deepEqual(errors,[])
  })
  await page.routeWebSocket('**/api/ws**', ws => {
    socket = ws
    ws.onMessage(token => {
      if (token !== 'session') errors.push('Wrong WS token')
      subscriptions.push(new URL(ws.url()).searchParams)
    })
  })
  await page.route('**/*',async route => {
    const req = route.request()
    const {pathname,searchParams} = new URL(req.url())
    const json = data => route.fulfill({json:data})
    if (!pathname.startsWith('/api/')) {
      const path = pathname === '/' ? '/index.html' : pathname
      const type = {js:'text/javascript',css:'text/css',html:'text/html'}[path.split('.').at(-1)]
      if (!type) return route.abort()
      return route.fulfill({body:await readFile('dist'+path), contentType:type})
    }
    requests.push(pathname)
    if (pathname === '/api/login') {
      if (req.postDataJSON().token !== 'a'.repeat(64)) errors.push('Wrong ticket')
      return json({token:'session'})
    }
    if (req.headers().authorization !== 'Bearer session') errors.push('Missing authorization')
    if (pathname === '/api/state') return json(state)
    if (pathname === '/api/log-view') {
      const limit = Number(searchParams.get('limit'))
      return json({text:Array.from({length:limit},(_,i)=>`Entry ${i+1} <example>\n`).join('')})
    }
    if (pathname === '/api/browse') {
      const path = searchParams.get('path')
      if (!path) return json({paths:['/volume1'],selectable:false})
      if (path === '/volume1') return json({paths:['/volume1/Photos'],selectable:false})
      return json({paths:[],selectable:true})
    }
    if (pathname === '/api/list') {
      const total = searchParams.get('queue') === 'conflicts' ? 1001 : 1
      const offset = Number(searchParams.get('offset'))
      const length = Math.min(total-offset, Number(searchParams.get('limit')))
      return json({total, items:Array.from({length},(_,i) => file(i+offset)),
        transfer: {done:10485760,total:41943040,bytesPerSecond:1048576}})
    }
    if (pathname === '/api/preview') {
      return route.fulfill({contentType:'image/svg+xml',body:'<svg xmlns="http://www.w3.org/2000/svg" width="60" height="60"><rect height="60" width="60" fill="#6ab"/></svg>'})
    }
    if (pathname === '/api/action') {
      const body = req.postDataJSON()
      actions.push(body)
      if (body.action === 'ignore') return json({ignorePending:true})
      if (['pause','resume'].includes(body.action)) state.roots.find(r => r.id === body.root).paused = body.action === 'pause'
      if (body.action === 'setup') return json({token:'pairing'})
      if (body.action === 'pair') Object.assign(state,fixture())
      return json({})
    }
    return route.abort()
  })
  await page.goto('https://local.test/#login='+'a'.repeat(64))
  await page.waitForSelector('h1')
  assert.equal(page.url(),'https://local.test/')
  const action = key => page.locator(`[data-action="${key}"]`).first().click()
  const confirm = () => page.locator('dialog .actions button:last-child').click()
  const fits = async () => {
    assert.equal(await page.evaluate(() => [...document.querySelectorAll('html,main,article,dialog[open]')]
      .every(el => el.scrollWidth <= el.clientWidth + 1)),true)
  }
  return {page, actions, requests, subscriptions, action, confirm, fits, state, push: data => socket.send(JSON.stringify(data))}
}

test('Home sums current file counts and each folder shows only its own run', async t => {
  const first=fixture().roots[0]
  const second={...first,id:'root-2',local:'/volume1/Movies',done:600,total:605,syncing:5}
  const {page,action} = await open(t,{roots:[first,second]})
  const card=page.locator('.status-card')
  assert.match(await card.innerText(),/1,099 of 1,107 files synced · 8 remaining/)
  assert.deepEqual(await page.locator('.totals b').allTextContents(),['1,099','8','2,002'])
  assert.equal(await card.locator('progress').getAttribute('value'),'1099')
  await action('folder')
  assert.match(await card.innerText(),/499 of 502 files synced · 3 remaining/)
  assert.deepEqual(await page.locator('.totals b').allTextContents(),['499','3','1,001'])
})

test('setup, pairing and mapping via the shared-folder browser', async t => {
  const {page,action,actions,fits,confirm} = await open(t,{paired:false,name:'',peer:''},390)
  await fits()
  await page.fill('[name=name]','Studio')
  await page.fill('[name=address]','http://studio.test:8743')
  await page.click('#setup button')
  await page.waitForSelector('#pair')
  assert.equal(await page.inputValue('.ticket input'),'pairing')
  await page.fill('[name=address]','http://100.64.0.2:8743')
  await page.fill('[name=token]','other')
  assert.equal(await page.inputValue('#pair [name=address]'),'https://100.64.0.2:8743')
  await page.locator('#pair').getByRole('button',{name:'Pair devices'}).click()
  await action('add')
  await action('browse')
  await action('open')
  await page.locator('[data-path="/volume1/Photos"]').waitFor()
  assert.equal(await page.locator('[data-action=use]').count(),0)
  await action('open')
  await action('use')
  await page.fill('[name=remote]','/volume1/Pictures')
  await fits()
  await confirm()
  await page.waitForSelector('dialog',{state:'hidden'})
  assert.deepEqual(actions,[
    {action:'setup',name:'Studio',address:'https://studio.test:8743',port:8743},
    {action:'pair',address:'https://100.64.0.2:8743',token:'other',coordinator:true},
    {action:'root',local:'/volume1/Photos',remote:'/volume1/Pictures',hours:24},
  ])
})

test('edit saved NAS details from pairing without submitting the peer form', async t => {
  const {page,actions,fits} = await open(t,{
    paired:false, name:'Wrong', address:'https://wrong.test:9843', port:9843,
  },390)
  await page.getByRole('button',{name:'Back',exact:true}).click()
  assert.equal(await page.inputValue('#setup [name=name]'),'Wrong')
  assert.equal(await page.inputValue('#setup [name=address]'),'https://wrong.test:9843')
  assert.equal(await page.inputValue('#setup [name=port]'),'9843')
  assert.deepEqual(actions,[])
  await page.fill('#setup [name=name]','Studio')
  await page.fill('#setup [name=address]','https://studio.test:8743')
  await page.getByRole('button',{name:'Continue'}).click()
  await page.waitForSelector('#pair')
  await fits()
  await page.getByRole('button',{name:'1. This NAS'}).click()
  assert.equal(await page.inputValue('#setup [name=name]'),'Studio')
  assert.equal(await page.inputValue('#setup [name=address]'),'https://studio.test:8743')
  assert.deepEqual(actions,[{action:'setup',name:'Studio',address:'https://studio.test:8743',port:8743}])
})

test('conflict details, lazy thumbnails, paged selection and 1,001 decisions', async t => {
  const {page,action,actions,requests,confirm,fits} = await open(t)
  await fits()
  await action('conflicts')
  await page.waitForSelector('.version img')
  assert.equal(await page.locator('.version img').first().evaluate(img => getComputedStyle(img).objectFit),'contain')
  assert.deepEqual(await page.locator('.badge').allTextContents(),['Larger','Newer'])
  assert.equal(await page.locator('.different').count(),6)
  assert.ok(requests.filter(p => p === '/api/preview').length < 50)
  await fits()
  const images = await page.locator('.conflict-row img').nth(1).elementHandle()
  const first = await page.locator('.conflict-row img').first().elementHandle()
  await page.locator('[data-action=inspect]').nth(1).click()
  await page.getByText('Not present on this NAS').waitFor()
  assert.ok(await first.evaluate(img => img.isConnected))
  assert.ok(await images.evaluate(img => img.isConnected))
  assert.equal(await page.locator('.version img').getAttribute('src'),await images.getAttribute('src'))
  await action('select')
  await action('next')
  await page.getByText('1 selected',{exact:true}).waitFor()
  await action('all')
  await page.getByText('Keep both').click()
  assert.equal(actions.length,0)
  await confirm()
  await page.waitForSelector('dialog',{state:'hidden'})
  assert.deepEqual(actions.map(a => [a.action,a.choice,a.ids.length]),[['resolve','both',1000],['resolve','both',1]])
  assert.equal(new Set(actions.flatMap(a => a.ids)).size,1001)
})

test('conflict reloads retain the current page and details until the new list arrives', async t => {
  const {page,action,confirm} = await open(t)
  const delayList = async () => {
    let release
    const gate = new Promise(resolve => { release = resolve })
    await page.route('**/api/list?*',async route => {
      await gate
      await route.fallback()
    },{times:1})
    return release
  }
  const spinner = page.getByRole('status',{name:'Refreshing conflicts'})
  const loading = page.getByText('Loading files…')
  const initial = await delayList()
  await action('conflicts')
  await loading.waitFor()
  initial()
  await page.locator('[data-action=inspect]').nth(1).click()
  const details = page.locator('.versions h2')
  const previous = await details.textContent()
  const next = await delayList()
  await action('next')
  await spinner.waitFor()
  assert.equal(await spinner.evaluate(el => el.previousElementSibling.textContent.trim()), 'Select all 1,001')
  assert.equal(await loading.count(),0)
  assert.equal(await details.textContent(),previous)
  assert.match(await page.locator('page-controls').innerText(),/1–50/)
  assert.ok(await page.getByText('Keep local').isDisabled())
  next()
  await spinner.waitFor({state:'hidden'})
  assert.match(await details.textContent(),/Preview <50>/)
  await page.getByText('Keep local').click()
  const resolved = await delayList()
  await confirm()
  await spinner.waitFor()
  assert.equal(await loading.count(),0)
  assert.match(await details.textContent(),/Preview <50>/)
  resolved()
  await spinner.waitFor({state:'hidden'})
  assert.match(await details.textContent(),/Preview <0>/)
  await page.route('**/api/list?*',route=>route.fulfill({status:504,body:'Timeout'}),{times:1})
  await action('next')
  await page.getByText('Retry refresh').waitFor()
  assert.equal(await spinner.count(),0)
  assert.match(await details.textContent(),/Preview <0>/)
  await action('retry-conflicts')
  await page.locator('.versions h2').filter({hasText:'Preview <50>'}).waitFor()
})

test('folder icons reflect status and the conflict badge never wraps', async t => {
  const base=fixture().roots[0]
  const roots=[
    {...base,local:'/volume1/Very long shared folder name that must truncate',conflicts:3193},
    {...base,id:'sync',conflicts:0},
    {...base,id:'complete',conflicts:0,syncing:0,queues:[]},
  ]
  const {page}=await open(t,{roots})
  const folders=page.locator('[aria-label=Folders] button')
  assert.deepEqual(await folders.evaluateAll(nodes=>nodes.map(n=>n.dataset.icon)),['FolderClock','FolderSync','FolderCheck'])
  const badge=folders.first().locator('b')
  assert.equal(await badge.textContent(),'3,193')
  assert.ok(await badge.evaluate(n=>n.offsetHeight<=Math.ceil(parseFloat(getComputedStyle(n).lineHeight)) && n.getBoundingClientRect().right<=n.parentElement.getBoundingClientRect().right))
})

test('queue details report file counts while Syncing reports transfer bytes', async t => {
  const {page,action,push,state} = await open(t)
  await action('folder')
  await page.click('[data-tab=queues]')
  await page.click('[data-queue=files]')
  await page.getByText('13 / 42 files').waitFor()
  const bar = page.locator('.transfer progress')
  assert.equal(await bar.getAttribute('value'),'13')
  assert.equal(await bar.getAttribute('max'),'42')
  await page.waitForLoadState('networkidle')
  push({state,list:{total:1,items:[{...file(0),filesDone:26}]}})
  await page.getByText('26 / 42 files').waitFor()
  await action('back')
  await page.click('[data-queue=sync]')
  await page.getByText('0 / 1 file',{exact:true}).waitFor()
  await page.evaluate(() => { performance.now = () => 0 })
  await page.click('[data-tab=syncing]')
  await page.getByText('256 B / 1 KiB').waitFor()
  assert.equal(await bar.getAttribute('max'),'1024')
  const summary=page.locator('.sync-summary')
  for (const label of ['499 / 502 files','10 MiB / 40 MiB','25%','8.39 Mbps','Time remaining: 30s']) {
    assert.ok((await summary.innerText()).includes(label))
  }
  assert.equal(await summary.locator('progress').getAttribute('value'),'10485760')
  await page.waitForLoadState('networkidle')
  const items = [true,false].map((sourceLocal,i) => ({...file(i),sourceLocal,action:'create',status:'running'}))
  const faster = {state,list:{total:2,items,transfer:{done:20971520,total:41943040,bytesPerSecond:2097152}}}
  await page.evaluate(() => { performance.now = () => 14999 })
  push(faster)
  await summary.getByText('16.78 Mbps').waitFor()
  assert.deepEqual(await page.locator('.file-info small').allTextContents(),
    ['create · running · Studio → Archive','create · running · Archive → Studio'])
  assert.ok((await summary.innerText()).includes('Time remaining: 30s'))
  await page.evaluate(() => { performance.now = () => 15000 })
  push(faster)
  await summary.getByText('Time remaining: 10s').waitFor()
  push({state,list:{total:1,items:[file(0)],transfer:{done:10485760,total:41943040,bytesPerSecond:0}}})
  await summary.getByText('Time remaining: Estimating…').waitFor()
  assert.ok((await summary.innerText()).includes('0.00 Mbps'))
})

test('local logs show the selected tail and export exactly the visible snapshot', async t => {
  const {page,action,requests,fits} = await open(t,{coordinator:false},390)
  await action('logs')
  await page.getByText(/100 lines · Newest/).waitFor()
  await fits()
  for (const limit of [500,1000,5000]) {
    await page.getByLabel('Latest lines').selectOption(String(limit))
    await page.getByText(`${limit.toLocaleString()} lines · Newest`,{exact:false}).waitFor()
  }
  const output = page.locator('log-viewer pre')
  assert.equal(await output.locator('example').count(),0)
  assert.equal((await output.textContent()).trimEnd().split('\n').length,5000)
  const download = page.waitForEvent('download')
  await page.getByRole('button',{name:'Export'}).click()
  const file = await download
  assert.match(file.suggestedFilename(),/^TwinSync-Studio-.*\.txt$/)
  assert.equal(await readFile(await file.path(),'utf8'),await output.textContent())
  assert.equal(requests.filter(p=>p==='/api/log-view').length,4)
  await page.getByRole('button',{name:'Refresh'}).click()
  await page.getByText(/5,000 lines · Newest/).waitFor()
  assert.equal(requests.filter(p=>p==='/api/log-view').length,5)
})

test('folder controls pause and restart the same folder across tabs', async t => {
  const {page,action,actions,fits} = await open(t,{},390)
  await action('folder')
  await action('pause')
  await page.waitForSelector('.heading [data-action=resume]')
  assert.ok(await page.locator('.heading [data-action=scan]').isDisabled())
  await page.click('[data-tab=syncing]')
  await page.getByText(/Paused · Queued work/).waitFor()
  await fits()
  await action('resume')
  await page.waitForSelector('.heading [data-action=pause]')
  assert.ok(await page.locator('.heading [data-action=scan]').isEnabled())
  assert.deepEqual(actions,[{action:'pause',root:'root-1'},{action:'resume',root:'root-1'}])
})

test('replica hides coordinator actions and can resolve a conflict at phone width', async t => {
  const {page,action,actions,confirm,fits} = await open(t,{coordinator:false},375)
  await fits()
  await action('settings')
  assert.ok(await page.locator('textarea').isDisabled())
  assert.equal(await page.locator('[data-action=handover],[data-action=add]').count(),0)
  await action('folder')
  assert.equal(await page.locator('[data-action=pause],[data-action=resume]').count(),0)
  await page.click('[data-tab=queues]')
  await page.click('[data-queue=sync]')
  await page.waitForSelector('.transfer')
  assert.equal(await page.locator('[data-action=remove],[data-action=restart],[data-action=scan]').count(),0)
  await fits()
  await action('conflicts')
  await page.waitForSelector('.version')
  await fits()
  await page.click('[data-choice=remote]')
  await confirm()
  await page.waitForSelector('dialog',{state:'hidden'})
  assert.deepEqual(actions,[{action:'resolve',choice:'remote',ids:['0']}])
})

test('settings retain edits on live updates; queue and recovery actions require confirmation', async t => {
  const {page,action,actions,confirm,push,state,subscriptions} = await open(t)
  await action('settings')
  await page.fill('textarea','*.bak\n*.tmp')
  await page.waitForLoadState('networkidle')
  push({state:{...state, online:false}})
  await page.getByText(/Archive is offline/).waitFor()
  assert.ok(await page.locator('[data-action=handover]').isDisabled())
  await page.click('#ignore button')
  await confirm()
  await page.waitForSelector('dialog',{state:'hidden'})
  push({state:{...state,ignore:['*.bak','*.tmp'],ignorePending:true}})
  await page.getByText(/Waiting for active work/).waitFor()
  assert.ok(await page.locator('#ignore button').isDisabled())
  push({state:{...state,ignore:['*.bak','*.tmp'],ignorePending:false}})
  await page.getByText(/Waiting for active work/).waitFor({state:'hidden'})
  assert.ok(await page.locator('#ignore button').isEnabled())
  await action('folder')
  await page.click('[data-tab=queues]')
  await page.click('[data-queue=sync]')
  await page.waitForSelector('.transfer')
  await action('restart')
  await confirm()
  await action('trash')
  await action('purge')
  await action('cancel')
  await action('restore')
  await confirm()
  await page.waitForSelector('dialog',{state:'hidden'})
  assert.ok(subscriptions.some(q => q.get('scope') === 'root-1' && q.get('queue') === 'sync'))
  assert.deepEqual(actions,[
    {action:'ignore',ignore:['*.bak','*.tmp']},
    {action:'restart',root:'root-1',queue:'sync'},
    {action:'restore',root:'root-1',id:'0'},
  ])
})
