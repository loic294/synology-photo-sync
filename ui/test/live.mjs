// Launched by tests/two_nodes.py against temporary, locally paired servers.
import {chromium} from 'playwright'
import assert from 'node:assert/strict'

const browser = await chromium.launch()
try {
  const desktop = process.env.TEST_DESKTOP
  const context = await browser.newContext()
  const page = await context.newPage()
  const errors = []
  page.on('pageerror', e => errors.push(e.message))
  page.setDefaultTimeout(10000)
  page.context().on('request', request => {
    if (new URL(request.url()).origin !== desktop) errors.push('Escaped DSM origin')
  })
  await page.goto(desktop)
  await page.context().addCookies([{name:'id', value:'test-session',url:desktop,httpOnly:true}])
  const direct = await page.context().newPage()
  const signIn = direct.waitForResponse(r => r.url().endsWith('/api/dsm-login'))
  await direct.goto(`${desktop}/twinsync/`)
  const result = await signIn
  if (!result.ok()) throw new Error((await result.json()).error)
  assert.equal(await result.request().headerValue('x-syno-token'), 'test-csrf')
  await direct.getByRole('heading',{name:'Home'}).waitFor()
  const stripped = await direct.request.post(`${desktop}/twinsync/api/dsm-login`, {
    headers: {'X-TwinSync-Login':'1'}, data:{},
  })
  assert.match((await stripped.json()).error, /DSM-15/)
  await direct.route('**/webapi/entry.cgi?*', route =>
    route.fulfill({json:{success:true,data:{synotoken:'test-csrf'}}}))
  await direct.route('**/webman/login.cgi?*', route => route.abort())
  await direct.reload()
  await direct.getByRole('heading',{name:'Home'}).waitFor()
  await direct.close()
  // Replace only the DSM-provided components; run the actual packaged window and service.
  await page.evaluate(() => {
    window.SYNO = {namespace(){}, SDS:{App:{TwinSync:{}}}}
    window.Vue = {extend(component){return component}}
  })
  await page.addScriptTag({path:'packaging/ui/TwinSync.js'})
  const snapshot = page.waitForEvent('websocket').then(ws => {
    assert.equal(new URL(ws.url()).origin, desktop.replace('http:', 'ws:'))
    return ws.waitForEvent('framereceived')
  })
  await page.evaluate(() => {
    const h = (tag, options, children) => {
      const node = document.createElement(tag)
      for (const [key,value] of Object.entries(options.attrs || {})) node.setAttribute(key,value)
      Object.assign(node.style,options.style)
      if (children) node.append(...[children].flat())
      return node
    }
    document.body.append(SYNO.SDS.App.TwinSync.Instance.render(h))
  })
  const data = JSON.parse((await snapshot).payload)
  assert.equal(data.state.name, 'beta')
  assert.equal(data.state.coordinator, false)
  const frame = page.frameLocator('v-app-window iframe')
  await frame.getByRole('heading',{name:'Home'}).waitFor()
  await frame.locator('nav [data-action="conflicts"]').click()
  await frame.locator('.conflict-row').first().waitFor()
  assert.equal(await frame.locator('.conflict-row').count(), 1)
  await frame.locator('[data-action=logs]').click()
  await frame.locator('log-viewer pre').getByText(/Starting TwinSync/).waitFor()
  assert.equal(page.context().pages().length, 1)
  assert.equal(await page.getByRole('link',{name:'Open in browser'}).count(), 0)
  const windowBody = page.locator('v-app-window')
  assert.deepEqual(await windowBody.locator('iframe').boundingBox(), await windowBody.boundingBox())
  // Simulate a DSM desktop retaining the pre-upgrade window component.
  await windowBody.evaluate(el => {
    el.innerHTML = `<div style="height:100%;display:flex;flex-direction:column">
      <a href="/twinsync/" target="_blank" style="padding:6px 12px">Open in browser</a>
      <iframe title="TwinSync" src="/twinsync/" style="width:100%;flex:1;min-height:0;border:0"></iframe>
    </div>`
  })
  await frame.getByRole('heading',{name:'Home'}).waitFor()
  assert.equal(await windowBody.locator('a').count(),0)
  assert.deepEqual(await windowBody.locator('iframe').boundingBox(),await windowBody.boundingBox())
  const standalone = await context.newPage()
  await standalone.goto(`${desktop}/twinsync/`)
  await standalone.getByRole('heading',{name:'Home'}).waitFor()
  assert.equal(standalone.url(),`${desktop}/twinsync/`)
  await standalone.reload()
  await standalone.getByRole('heading',{name:'Home'}).waitFor()
  await standalone.goto(`${desktop}/webman/3rdparty/TwinSync/launch.cgi`)
  await standalone.getByRole('heading',{name:'Home'}).waitFor()
  assert.equal(standalone.url(),`${desktop}/twinsync/`)
  await page.context().clearCookies()
  await standalone.reload()
  await standalone.getByText(/DSM-14/).waitFor()
  assert.equal((await page.request.get(`${desktop}/twinsync/`)).headers()['content-security-policy'], "frame-ancestors 'self'")
  assert.equal((await page.request.get(`${desktop}/twinsync/api/state`)).status(),401)
  assert.equal((await page.request.get(`${desktop}/twinsync/api/logs`)).status(),404)
  assert.equal((await page.request.get(`${desktop}/twinsync/api/log-view?limit=100`)).status(),401)
  assert.equal((await page.request.post(`${desktop}/twinsync/peer`)).status(),404)
  assert.deepEqual(errors, [])
} finally {
  await browser.close()
}
