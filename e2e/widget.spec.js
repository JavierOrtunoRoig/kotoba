import assert from 'node:assert/strict';
import path from 'node:path';

describe('widget scheduler refresh on Windows', () => {
  it('preserves a partial answer and feedback across real scheduled firings', async () => {
    await $('.dropzone').waitForDisplayed({ timeout: 30000 });
    await browser.execute((selected) => { window.__KOTOBA_E2E_DECK = selected; }, path.resolve('e2e/widget-deck.txt'));
    await $('.dropzone').click();
    const confirm = await $('button*=Importar con este mapeo');
    await confirm.waitForEnabled({ timeout: 30000 });
    for (const [label, value] of [['Lectura', '0'], ['Significado', '1'], ['Kanji', '']]) {
      await browser.execute((name, choice) => {
        const select = document.querySelector(`select[aria-label="${name}"]`);
        select.value = choice;
        select.dispatchEvent(new Event('change', { bubbles: true }));
      }, label, value);
    }
    await confirm.click();
    await $('button*=Empezar a repasar').waitForDisplayed({ timeout: 30000 });
    await browser.executeAsync(async (done) => {
      try {
        const settings = await window.__TAURI__.core.invoke('get_settings');
        Object.assign(settings, { mode: 'widget', dnd_enabled: false, suppress_fullscreen: false,
          interval_min_minutes: 1, interval_max_minutes: 1, direction_mode: 'alternate' });
        await window.__TAURI__.core.invoke('update_settings', { settings });
        done(null);
      } catch (error) { done(String(error)); }
    }).then((error) => { if (error) throw new Error(error); });
    await browser.waitUntil(async () => (await browser.tauri.listWindows()).includes('widget'), { timeout: 30000 });
    await browser.tauri.switchWindow('widget');
    await browser.waitUntil(async () => await browser.tauri.execute(() => !!document.querySelector('.popup-input')), { timeout: 30000 });
    const initial = await browser.tauri.execute(async () => {
      window.__schedulerEvents = 0;
      await window.__TAURI__.event.listen('challenge:show', () => { window.__schedulerEvents++; });
      const input = document.querySelector('.popup-input');
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(input, 'partial');
      input.dispatchEvent(new Event('input', { bubbles: true }));
      return document.querySelector('.popup-prompt').textContent;
    });
    await browser.waitUntil(async () => await browser.tauri.execute(() => window.__schedulerEvents >= 1), { timeout: 105000, interval: 1000, timeoutMsg: 'First scheduled widget refresh did not arrive' });
    const typing = await browser.tauri.execute(() => ({ prompt: document.querySelector('.popup-prompt')?.textContent, answer: document.querySelector('.popup-input')?.value }));
    assert.deepEqual(typing, { prompt: initial, answer: 'partial' });
    await browser.tauri.execute(() => document.querySelector('.popup-form').requestSubmit());
    await browser.waitUntil(async () => await browser.tauri.execute(() => !!document.querySelector('.popup-feedback')), { timeout: 30000 });
    const feedback = await browser.tauri.execute(() => ({ text: document.querySelector('.popup-feedback').textContent, events: window.__schedulerEvents }));
    await browser.waitUntil(async () => await browser.tauri.execute((_, count) => window.__schedulerEvents > count, feedback.events), { timeout: 80000, interval: 1000, timeoutMsg: 'Second scheduled widget refresh did not arrive' });
    assert.equal(await browser.tauri.execute(() => document.querySelector('.popup-feedback')?.textContent), feedback.text);
    await browser.tauri.execute(() => [...document.querySelectorAll('button')].find((button) => button.textContent.includes('Siguiente')).click());
    await browser.waitUntil(async () => await browser.tauri.execute(() => !!document.querySelector('.popup-input')), { timeout: 30000 });
    assert.notEqual(await browser.tauri.execute(() => document.querySelector('.popup-prompt').textContent), initial);
  });
});

