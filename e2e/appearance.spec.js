import assert from 'node:assert/strict';

const appearance = () => browser.execute(() => [document.documentElement.dataset.theme, document.documentElement.style.getPropertyValue('--ui-scale')]);
const settings = () => browser.executeAsync(async done => done(await window.__TAURI__.core.invoke('get_settings')));
const scale = value => browser.execute(value => {
  const input = document.querySelector('input[aria-label="Tamaño de la interfaz"]');
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(input, value);
  input.dispatchEvent(new Event('input', { bubbles: true }));
}, value);

describe('appearance persistence', () => {
  it('keeps visible and saved appearance consistent through discard, save and restart', async () => {
    await $('button=Ajustes').waitForExist({ timeout: 30000 });
    if (process.env.KOTOBA_E2E_PHASE === 'appearance-restart') {
      assert.deepEqual(await appearance(), ['dark', '1.1']);
      const persisted = await settings();
      assert.deepEqual([persisted.theme, persisted.font_scale], ['dark', 110]);
      return;
    }
    const original = await settings();
    assert.deepEqual([original.theme, original.font_scale], ['auto', 100]);
    const systemTheme = await browser.execute(() => matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
    const opposite = systemTheme === 'dark' ? 'Claro' : 'Oscuro';
    await $('button=Ajustes').click();
    await $(`button=${opposite}`).click();
    await scale('120');
    assert.deepEqual(await appearance(), [systemTheme === 'dark' ? 'light' : 'dark', '1.2']);
    let persisted = await settings();
    assert.deepEqual([persisted.theme, persisted.font_scale], ['auto', 100]);
    await $('button=Descartar').click();
    await $('button=Practicar').click();
    assert.deepEqual(await appearance(), [systemTheme, '1']);
    persisted = await settings();
    assert.deepEqual([persisted.theme, persisted.font_scale], ['auto', 100]);
    await $('button=Ajustes').click();
    await $('button=Oscuro').click();
    await scale('110');
    await $('button=Guardar cambios').click();
    await browser.waitUntil(async () => (await settings()).font_scale === 110);
    await $('button=Practicar').click();
    await browser.waitUntil(async () => (await appearance())[0] === 'dark');
    assert.deepEqual(await appearance(), ['dark', '1.1']);
    persisted = await settings();
    assert.deepEqual([persisted.theme, persisted.font_scale], ['dark', 110]);
  });
});
