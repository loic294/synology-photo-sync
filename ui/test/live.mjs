// Launched by tests/two_nodes.py against temporary, locally paired servers.
import {chromium} from 'playwright'
import assert from 'node:assert/strict'

const browser = await chromium.launch()
try {
  const [address, ticket] = JSON.parse(process.env.TEST_LOGIN)
  const page = await browser.newPage({ignoreHTTPSErrors:true})
  const errors = []
  page.on('pageerror', e => errors.push(e.message))
  page.setDefaultTimeout(10000)
  const snapshot = page.waitForEvent('websocket').then(ws => ws.waitForEvent('framereceived'))
  await page.goto(`${address}/#login=${ticket}`)
  const data = JSON.parse((await snapshot).payload)
  assert.equal(data.state.name, 'beta')
  assert.equal(data.state.coordinator, false)
  await page.getByRole('heading',{name:'Home'}).waitFor()
  await page.locator('nav [data-action="conflicts"]').click()
  await page.locator('.conflict-row').first().waitFor()
  assert.equal(await page.locator('.conflict-row').count(), 1)
  assert.deepEqual(errors, [])
} finally {
  await browser.close()
}
