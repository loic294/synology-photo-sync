// Launched by tests/two_nodes.py against temporary, locally paired servers.
import {chromium} from 'playwright'
import assert from 'node:assert/strict'

const browser = await chromium.launch()
try {
  const desktop = process.env.TEST_DESKTOP
  const page = await browser.newPage()
  const errors = []
  page.on('pageerror', e => errors.push(e.message))
  page.setDefaultTimeout(10000)
  page.context().on('request', request => {
    if (new URL(request.url()).origin !== desktop) errors.push('Escaped DSM origin')
  })
  await page.goto(desktop)
  await page.context().addCookies([{name:'id', value:'test-session',url:desktop,httpOnly:true}])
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
  assert.equal(page.context().pages().length, 1)
  const popup = page.waitForEvent('popup')
  await page.getByRole('link',{name:'Open in browser'}).click()
  const standalone = await popup
  await standalone.getByRole('heading',{name:'Home'}).waitFor()
  assert.equal(standalone.url(),`${desktop}/twinsync/`)
  await standalone.reload()
  await standalone.getByRole('heading',{name:'Home'}).waitFor()
  await standalone.goto(`${desktop}/webman/3rdparty/TwinSync/launch.cgi`)
  await standalone.getByRole('heading',{name:'Home'}).waitFor()
  assert.equal(standalone.url(),`${desktop}/twinsync/`)
  await page.context().clearCookies()
  await standalone.reload()
  await standalone.getByText('Sign in through DSM').waitFor()
  assert.equal((await page.request.get(`${desktop}/twinsync/`)).headers()['content-security-policy'], "frame-ancestors 'self'")
  assert.equal((await page.request.get(`${desktop}/twinsync/api/state`)).status(),401)
  assert.equal((await page.request.get(`${desktop}/twinsync/api/logs`)).status(),404)
  assert.equal((await page.request.post(`${desktop}/twinsync/peer`)).status(),404)
  assert.deepEqual(errors, [])
} finally {
  await browser.close()
}
