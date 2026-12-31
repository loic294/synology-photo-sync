// Launched by tests/two_nodes.py against temporary, locally paired servers.
import {chromium} from 'playwright'
import assert from 'node:assert/strict'

const browser = await chromium.launch()
try {
  const [address, ticket, nonce, desktop] = JSON.parse(process.env.TEST_LOGIN)
  const page = await browser.newPage({ignoreHTTPSErrors:true})
  const errors = []
  page.on('pageerror', e => errors.push(e.message))
  page.setDefaultTimeout(10000)
  const frameURL = `${address}/window/${nonce}`
  // Use a real loopback HTTPS origin for the desktop and redirect the CGI request.
  await page.route(`${desktop}/webman/3rdparty/TwinSync/launch.cgi?window=1`, route =>
    route.fulfill({status:302,headers:{location:`${frameURL}#login=${ticket}`}}))
  await page.goto(desktop)
  await page.setContent('<!doctype html><style>v-app-window{display:block;height:700px}</style><body></body>')
  // Replace only the DSM-provided components; run the actual packaged window and service.
  await page.evaluate(() => {
    window.SYNO = {namespace(){}, SDS:{App:{TwinSync:{}}}}
    window.Vue = {extend(component){return component}}
  })
  await page.addScriptTag({path:'packaging/ui/TwinSync.js'})
  const snapshot = page.waitForEvent('websocket').then(ws => ws.waitForEvent('framereceived'))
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
  assert.equal(await page.getByRole('link',{name:'Open in browser'}).getAttribute('target'), '_blank')
  assert.equal((await page.request.get(frameURL)).ok(), false)
  assert.equal((await page.request.get(address)).headers()['content-security-policy'], "frame-ancestors 'none'")
  assert.deepEqual(errors, [])
} finally {
  await browser.close()
}
