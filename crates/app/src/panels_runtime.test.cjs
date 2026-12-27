// node --test crates/app/src/panels_runtime.test.cjs
// Set PANEL_PNG_DIR to save the actual viewports. No network or native bridge.
const {test, before, after} = require('node:test');
const assert = require('node:assert/strict');
const {readFileSync, mkdirSync} = require('node:fs');
const {join} = require('node:path');
const {execFileSync} = require('node:child_process');
function playwright() {
  try { return require('playwright'); }
  catch (error) {
    if (error.code !== 'MODULE_NOT_FOUND') throw error;
    // Python Playwright also ships the Node driver.
    return require(execFileSync('python3', ['-c',
      'import pathlib, playwright; print(pathlib.Path(playwright.__file__).parent / "driver/package")'
    ], {encoding:'utf8'}).trim());
  }
}
const read = file => readFileSync(join(__dirname, file), 'utf8');
const runtime = read('panels_runtime.js');
const source = read('panels.rs');
const style = source.match(/const STYLE: &str = r#"([^]*?)"#;/)[1];
const report = JSON.parse(source.match(/format!\((".*?open:\{id\}.*?<\/div>"), esc\(&name\)/)[1]);
const rows = ['heimdall_deep_audit_2026_12_27', 'heimdall_deep_audit_2026_12_28',
  'Weekend', 'Applications', 'Tasks', 'Calendar', 'Notes', 'Archive', 'Last report']
  .map((name,i) => report.replaceAll('{id}', 'r'+i).replace('{}', name)).join('');
const panel = '<!doctype html><head><style>'+style+'</style></head><body><h1>Reports</h1><main>'+rows+'</main></body>';
const output = process.env.PANEL_PNG_DIR;
let browser;
before(async () => {
  if (output) mkdirSync(output, {recursive:true});
  browser = await playwright().chromium.launch({headless:true,
    args:['--disable-gpu','--disable-webgl','--disable-accelerated-2d-canvas','--mute-audio']});
});
after(async () => browser?.close());
for (const width of [320,360]) {
  async function load(t, html, config, send = false) {
    const page = await browser.newPage({offline:true, viewport:{width,height:420}});
    t.after(() => page.close());
    const setup = 'window.__HEIMDALL_PANEL='+JSON.stringify(config)+';'+
      (send ? 'window.heimdall={send(){}};' : '');
    await page.setContent(html.replace('</head>', '<script>'+setup+'</script><script>'+runtime+'</script></head>'));
    return page;
  }
  async function capture(page, name) {
    if (output) await page.screenshot({path:join(output, name+'-'+width+'.png')});
  }
  for (const send of [true,false]) test('UI-1 confirmation '+width+' transport='+send, async t => {
    const label = 'ClearArchivedApplicationNotificationsNow';
    assert.equal(label.length,40);
    const page = await load(t,panel,{confirm:{label,token:'fake'}},send);
    await page.evaluate(() => scrollTo(0,document.documentElement.scrollHeight));
    await capture(page,send?'confirm':'cancel');
    assert.equal(await page.locator('#__heimdall_confirm span').textContent(),label+'?');
    const buttons = await page.locator('#__heimdall_confirm button').evaluateAll(nodes =>
      nodes.map(b => {
        const r = b.getBoundingClientRect();
        return r.left>=0 && r.right<=innerWidth && r.top>=0 && r.bottom<=innerHeight &&
          document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)===b && b.textContent;
      }));
    assert.deepEqual(buttons,send?['Cancel','Do it']:['Cancel']);
    assert.ok(await page.evaluate(() => document.querySelector('main').getBoundingClientRect().bottom
      <= document.getElementById('__heimdall_confirm').getBoundingClientRect().top));
    await page.setViewportSize({width:700,height:420});
    await page.setViewportSize({width,height:420});
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => {
      scrollTo(0,document.documentElement.scrollHeight);
      resolve();
    }))));
    assert.ok(await page.evaluate(() => document.querySelector('main').getBoundingClientRect().bottom
      <= document.getElementById('__heimdall_confirm').getBoundingClientRect().top));
  });
  test('UI-3 distinct report suffixes '+width, async t => {
    const page = await load(t,panel,{});
    await capture(page,'reports');
    for (const id of ['r0','r1']) assert.ok(await page.locator('#'+id).evaluate(row => {
      const range = document.createRange();
      range.selectNodeContents(row.querySelector('b'));
      const end = row.querySelector('button').getBoundingClientRect().left;
      const rects = [...range.getClientRects()];
      return rects.length>0 && rects.every(r => r.width>0 && r.left>=0 && r.right<=end && r.bottom<=innerHeight);
    }));
  });
  for (const museum of [false,true]) test('UI-2 itinerary '+width+' museum='+museum, async t => {
    const page = await load(t,read('remote_lab/trip.html'),{state:{museum}});
    const go = anchor => page.evaluate(anchor => heimdallPanel.apply('scroll',{anchor}),anchor);
    await go('fraction:1');
    assert.ok(await page.evaluate(() => scrollY>0 && Math.abs(scrollY+innerHeight-document.documentElement.scrollHeight)<1));
    await go('text:Sunday');
    await capture(page,museum?'museum':'outdoors');
    const target = page.locator(museum?'#answer-tail .mus':'#change .out');
    assert.ok(await target.evaluate(el => [...el.getClientRects()].some(r => r.top>=-1 && r.bottom<=innerHeight)));
    await go('#sunday');
    assert.ok(await page.locator('#sunday h2').evaluate(el => el.getBoundingClientRect().bottom<=innerHeight && el.getBoundingClientRect().top>=-1));
  });
}
