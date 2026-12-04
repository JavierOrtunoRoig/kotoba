import assert from 'node:assert/strict';

function invoke(command, args = {}) {
  return browser.executeAsync(async (command, args, done) => {
    try { done({ value: await window.__TAURI__.core.invoke(command, args) }); }
    catch (error) { done({ failure: String(error) }); }
  }, command, args);
}

async function checkInterruptedSync() {
  const ankiUrl = process.env.KOTOBA_E2E_ANKI_URL;
  const { value: before } = await invoke('ankiconnect_last_result');
  await fetch(`${ankiUrl}/empty`, { method: 'POST' });
  await fetch(`${ankiUrl}/hold-snapshot`, { method: 'POST' });
  try {
    await browser.execute(() => {
      window.interruptedSync = { pending: true };
      window.__TAURI__.core.invoke('synchronize_ankiconnect').then(
        () => { window.interruptedSync = { pending: false }; },
        error => { window.interruptedSync = { pending: false, failure: String(error) }; },
      );
    });
    await browser.waitUntil(async () => (await (await fetch(`${ankiUrl}/snapshot-held`)).text()) === 'yes', { timeout: 5000 });
    const overlap = await invoke('e2e_scheduled_anki_sync');
    assert.match(overlap.failure, /operation is in progress/);
    const { value: practice } = await invoke('next_challenge');
    assert.ok(practice.item);
    const { value: progress } = await invoke('get_stats');
    assert.equal(progress.new_available, 2);
    const { value: settings } = await invoke('get_settings');
    const disabled = await invoke('update_settings', { settings: { ...settings, ankiconnect_enabled: false } });
    assert.equal(disabled.value.ankiconnect_enabled, false);
    const enabled = await invoke('update_settings', { settings });
    assert.equal(enabled.value.ankiconnect_enabled, true);
  } finally {
    await fetch(`${ankiUrl}/release-snapshot`, { method: 'POST' });
    await fetch(`${ankiUrl}/online`, { method: 'POST' });
  }
  await browser.waitUntil(async () => !(await browser.execute(() => window.interruptedSync.pending)), { timeout: 10000 });
  const interrupted = await browser.execute(() => window.interruptedSync);
  assert.match(interrupted.failure ?? '', /settings changed/);
  const { value: after } = await invoke('ankiconnect_last_result');
  assert.deepEqual(after, before);
  const { value: boot } = await invoke('bootstrap');
  assert.equal(boot.item_count, 2);
}

describe('AnkiConnect manual import', () => {
  it('confirms the profile, imports a subdeck and preserves an existing word', async () => {
    await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/online`, { method: 'POST' });
    const firstRun = process.env.KOTOBA_E2E_PHASE === 'anki-first';
    const settings = await $(firstRun ? 'button=Conectar AnkiConnect' : 'button*=Ajustes');
    await settings.waitForDisplayed({ timeout: 30000 });
    await settings.click();
    const enable = await $('button[role="switch"][aria-label="Activar AnkiConnect"]');
    await enable.waitForDisplayed({ timeout: 30000 });
    await enable.click();
    await $('button=Guardar cambios').click();
    const connect = await $('button=Comprobar conexión');
    await connect.waitForEnabled({ timeout: 30000 });
    await $('button=Comprobar conexión').click();
    const confirmation = await $('[role="group"][aria-label="Confirmar perfil de Anki"]');
    await confirmation.waitForDisplayed({ timeout: 30000 });
    assert.match(await confirmation.getText(), /mismo nombre/);
    await confirmation.$('button=Confirmar').click();
    const deck = await $('#anki-deck');
    await deck.waitForDisplayed({ timeout: 30000 });
    await browser.execute(() => {
      const select = document.querySelector('#anki-deck');
      select.value = 'Japanese';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    const inspect = await $('button=Revisar mapeo e importar');
    await inspect.waitForEnabled({ timeout: 10000 });
    await inspect.click();
    const importButton = await $('button=Importar con este mapeo');
    try { await importButton.waitForEnabled({ timeout: 10000 }); }
    catch (error) { throw new Error(`${error.message}\nPage: ${await $('body').getText()}`); }
    await importButton.click();
    if (!firstRun) {
      const preview = await $('[role="group"][aria-label="Revisar reemplazo del mazo"]');
      await preview.waitForDisplayed({ timeout: 30000 });
      assert.match(await preview.getText(), /ねこ/);
      await preview.$('button=Cancelar').click();
      const unchanged = await browser.executeAsync(async (done) => done(await window.__TAURI__.core.invoke('ankiconnect_selection')));
      assert.equal(unchanged, null);
      await inspect.click();
      const retryImport = await $('button=Importar con este mapeo');
      await retryImport.waitForEnabled({ timeout: 10000 });
      await retryImport.click();
      const retryPreview = await $('[role="group"][aria-label="Revisar reemplazo del mazo"]');
      await retryPreview.waitForDisplayed({ timeout: 30000 });
      await browser.execute(() => {
        const source = document.querySelector('[role="group"][aria-label="Revisar reemplazo del mazo"] select');
        source.value = '__keep__';
        source.dispatchEvent(new Event('change', { bubbles: true }));
      });
      const confirm = await retryPreview.$('button=Confirmar reemplazo');
      await confirm.waitForEnabled({ timeout: 10000 });
      await confirm.click();
    }
    const expectedSummary = firstRun ? 'Importadas 2 palabras; omitidas 0' : 'Mazo vinculado. Se omitieron 1';
    try { await browser.waitUntil(async () => (await $('body').getText()).includes(expectedSummary), { timeout: 30000 }); }
    catch (error) { throw new Error(`${error.message}\nPage: ${await $('body').getText()}`); }
    const selection = await browser.executeAsync(async (done) => done(await window.__TAURI__.core.invoke('ankiconnect_selection')));
    assert.equal(selection.profile, 'Japanese');
    assert.equal(selection.deck, 'Japanese');
    assert.equal(selection.types[0].mapping.reading, 0);
    assert.equal(selection.types[0].mapping.audio, 2);
    const challenge = await browser.executeAsync(async (done) => done(await window.__TAURI__.core.invoke('next_challenge')));
    assert.ok(firstRun ? ['いぬ', 'ねこ'].includes(challenge.item.reading) : challenge.item.reading === 'いぬ');
    assert.equal(challenge.item.has_audio, true);
    if (firstRun) {
      await checkInterruptedSync();
      // Exercise the same scheduled operation without waiting for its 15-minute timer.
      const scheduled = () => browser.executeAsync(async (done) => {
        try { await window.__TAURI__.core.invoke('e2e_scheduled_anki_sync'); done(null); }
        catch (error) { done(String(error)); }
      });
      await $('button*=Practicar').click();
      const input = await $('.answer-input');
      await input.waitForDisplayed({ timeout: 10000 });
      await input.setValue('draft answer');
      const original = await $('.prompt').getText();
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/empty`, { method: 'POST' });
      assert.equal(await scheduled(), null);
      await browser.waitUntil(async () => (await $('.rail-meta').getText()).includes('0 nuevas'), { timeout: 10000 });
      assert.equal(await $('.prompt').getText(), original);
      assert.equal(await input.getValue(), 'draft answer');
      const totalsAfterRetirement = await $('.rail-meta').getText();
      await browser.executeAsync(async (done) => {
        window.syncEvents = 0;
        await window.__TAURI__.event.listen('library:changed', () => { window.syncEvents++; });
        done();
      });
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/offline`, { method: 'POST' });
      assert.ok(await scheduled());
      const { value: failed } = await invoke('ankiconnect_last_result');
      assert.match(failed.error, /HTTP error/);
      assert.equal(await $('.prompt').getText(), original);
      assert.equal(await input.getValue(), 'draft answer');
      assert.equal(await $('.rail-meta').getText(), totalsAfterRetirement);
      assert.equal(await browser.execute(() => window.syncEvents), 0);
      await $('button=No lo sé').click();
      await $('[role="status"].feedback').waitForDisplayed({ timeout: 10000 });
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/online`, { method: 'POST' });
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/empty`, { method: 'POST' });
      assert.equal(await scheduled(), null);
      await browser.waitUntil(async () => (await browser.execute(() => window.syncEvents)) >= 1);
      assert.equal(await browser.execute(() => window.syncEvents), 1);
      const { value: recorded } = await invoke('ankiconnect_last_result');
      assert.ok(recorded.summary);
      assert.equal(await $('.prompt').getText(), original);
      assert.equal(await $('[role="status"].feedback').isDisplayed(), true);
      await $('button*=Siguiente').click();
      await $('.empty-card').waitForDisplayed({ timeout: 10000 });
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/added`, { method: 'POST' });
      assert.equal(await scheduled(), null);
      await $('.answer-input').waitForDisplayed({ timeout: 10000 });
      assert.match(await $('.prompt').getText(), /とり|bird/);
      await browser.waitUntil(async () => !(await $('.rail-meta').getText()).includes('0 nuevas'), { timeout: 10000 });
      await $('button*=Ajustes').click();
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/online`, { method: 'POST' });
      await $('button=Sincronizar ahora').click();
      await browser.waitUntil(async () => (await $('body').getText()).includes('Sincroniz'), { timeout: 10000 });
      await $('button=Sincronizar ahora').waitForEnabled({ timeout: 30000 });
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/media-fail`, { method: 'POST' });
      await $('button=Sincronizar ahora').click();
      await browser.waitUntil(async () => (await $('body').getText()).includes('No se pudo recuperar el audio de 2 notas'), { timeout: 30000 });
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/offline`, { method: 'POST' });
      const audio = await browser.executeAsync(async (id, done) => done(await window.__TAURI__.core.invoke('get_audio', { itemId: id })), challenge.item.id);
      assert.deepEqual(audio, [97, 117, 100, 105, 111]);
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/online`, { method: 'POST' });
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/media-ok`, { method: 'POST' });
      await $('button=Sincronizar ahora').click();
      await browser.waitUntil(async () => {
        const result = await browser.executeAsync(async (done) => done(await window.__TAURI__.core.invoke('ankiconnect_last_result')));
        return result?.summary?.audio_pending === 0;
      }, { timeout: 30000 });
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/conflict`, { method: 'POST' });
      await $('button=Sincronizar ahora').click();
      const conflicts = await $('[role="group"][aria-label="Conflictos de fuentes"]');
      await conflicts.waitForDisplayed({ timeout: 30000 });
      assert.match(await conflicts.getText(), /ankiconnect:Japanese:203/);
      await conflicts.$('input[value="ankiconnect:Japanese:203"]').click();
      await conflicts.$('button=Usar fuente seleccionada').click();
      await conflicts.waitForDisplayed({ reverse: true, timeout: 10000 });
      await browser.waitUntil(async () => !(await $('body').getText()).includes('Hay notas pendientes.'), { timeout: 10000 });
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/mapping`, { method: 'POST' });
      await $('button=Sincronizar ahora').click();
      await browser.waitUntil(async () => (await $('body').getText()).includes('pendientes'), { timeout: 10000 });
      await $('button=Revisar mapeos').click();
      const saveMappings = await $('button=Guardar mapeos y sincronizar');
      await saveMappings.waitForEnabled({ timeout: 30000 });
      await saveMappings.click();
      await saveMappings.waitForDisplayed({ reverse: true, timeout: 30000 });
      const result = await browser.executeAsync(async (done) => done(await window.__TAURI__.core.invoke('ankiconnect_last_result')));
      assert.equal(result.summary.pending, 0);
      await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/collision`, { method: 'POST' });
      await $('button=Sincronizar ahora').click();
      const collisions = await $('[role="group"][aria-label="Palabras coincidentes"]');
      await collisions.waitForDisplayed({ timeout: 30000 });
      assert.match(await collisions.getText(), /archivado sin borrarse/);
      await collisions.$$('input[type="radio"]')[1].click();
      await collisions.$('button=Unificar con el progreso seleccionado').click();
      await collisions.waitForDisplayed({ reverse: true, timeout: 10000 });
      const afterMerge = await browser.executeAsync(async (done) => done(await window.__TAURI__.core.invoke('bootstrap')));
      assert.equal(afterMerge.item_count, 1);
    }
    await fetch(`${process.env.KOTOBA_E2E_ANKI_URL}/offline`, { method: 'POST' });
    await $('button=Comprobar conexión').click();
    await browser.waitUntil(async () => (await $('body').getText()).includes('AnkiConnect returned an HTTP error'), { timeout: 10000 });
    assert.doesNotMatch(await $('body').getText(), /Conectado\. Perfil activo/);
    const afterFailure = await browser.executeAsync(async (done) => done(await window.__TAURI__.core.invoke('bootstrap')));
    assert.equal(afterFailure.item_count, firstRun ? 1 : 2);
  });
});
