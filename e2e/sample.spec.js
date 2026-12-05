import assert from 'node:assert/strict';

describe('offline sample onboarding', () => {
  it('starts a review from a fresh profile and records it in history', async () => {
    let page;
    await browser.waitUntil(async () => {
      try {
        const targets = await (await fetch(`http://127.0.0.1:${process.env.KOTOBA_E2E_DEBUG_PORT}/json`)).json();
        page = targets.find(target => target.type === 'page' && target.url.includes('index.html')) ?? targets.find(target => target.type === 'page');
        return !!page;
      } catch { return false; }
    }, { timeout: 15000, interval: 250 });
    assert.ok(page, 'WebView2 debugging target is available');
    const socket = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = reject; });
    const command = (id, method, params = {}) => new Promise((resolve, reject) => {
      const listener = event => {
        const response = JSON.parse(event.data);
        if (response.id !== id) return;
        socket.removeEventListener('message', listener);
        response.error ? reject(new Error(response.error.message)) : resolve(response.result);
      };
      socket.addEventListener('message', listener);
      socket.send(JSON.stringify({ id, method, params }));
    });
    await command(1, 'Network.enable');
    await command(2, 'Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
    const offline = await browser.executeAsync(async done => {
      try { await fetch('https://example.com/', { mode: 'no-cors' }); done(false); }
      catch { done(true); }
    });
    assert.equal(offline, true, 'WebView network is offline');
    const started = Number(process.env.KOTOBA_E2E_STARTED);
    const sample = await $('button=Probar muestra gratuita');
    await sample.waitForDisplayed({ timeout: 30000 });
    assert.match(await $('body').getText(), /Prueba opcional/);
    for (const [width, height] of [[820, 600], [1120, 780]]) {
      await browser.setWindowSize(width, height);
      const layout = await browser.execute(() => {
        const description = document.querySelector('.sample-option .sub').getBoundingClientRect();
        const button = document.querySelector('.sample-option button').getBoundingClientRect();
        return { gap: button.top - description.bottom, left: button.left, right: button.right, viewport: document.documentElement.clientWidth };
      });
      assert.ok(layout.gap >= 8, `Sample description and button have space at ${width}x${height}: ${layout.gap}`);
      assert.ok(layout.left >= 0 && layout.right <= layout.viewport, `Sample button fits at ${width}x${height}`);
    }
    await sample.click();
    const input = await $('.answer-input');
    await input.waitForDisplayed({ timeout: 30000 });
    console.log(`Time from launch to first review: ${Date.now() - started} ms`);
    await input.setValue('test');
    await $('button[type="submit"]').click();
    await $('.feedback').waitForDisplayed({ timeout: 30000 });
    const reading = await $('.feedback .reading').getText();
    await $('button=Progreso').click();
    await $('.achievements-panel').waitForExist({ timeout: 30000 });
    for (const [width, height] of [[820, 600], [1120, 780]]) {
      await browser.setWindowSize(width, height);
      const layout = await browser.execute(() => {
        const achievements = document.querySelector('.achievements-panel').getBoundingClientRect();
        const activity = document.querySelector('.activity-panel').getBoundingClientRect();
        return { gap: activity.top - achievements.bottom, left: activity.left, right: activity.right, viewport: document.documentElement.clientWidth };
      });
      assert.ok(layout.gap >= 10, `Progress panels have space at ${width}x${height}: ${layout.gap}`);
      assert.ok(layout.left >= 0 && layout.right <= layout.viewport, `Activity panel fits at ${width}x${height}`);
    }
    const row = await $('.history-table tbody tr');
    await row.waitForDisplayed({ timeout: 30000 });
    const historyText = await row.getProperty('textContent');
    assert.ok(historyText.includes(reading), 'History contains the reviewed word reading');
    socket.close();
  });
});


