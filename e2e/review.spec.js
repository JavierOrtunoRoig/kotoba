import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import path from 'node:path';

describe('desktop review persistence', () => {
  it('imports a deck, records an answer, and restores it after restart', async () => {
    const assertHidden = async () => {
      const visible = await browser.executeAsync(async (done) => {
        done(await window.__TAURI__.window.getCurrentWindow().isVisible());
      });
      assert.equal(visible, false, 'The test window must stay hidden');
    };
    await assertHidden();
    if (process.env.KOTOBA_E2E_PHASE === 'import') {
      await $('.dropzone').waitForDisplayed({ timeout: 30000 });
      const fixture = path.resolve('e2e/deck.txt');
      await browser.execute((selected) => {
        window.__KOTOBA_E2E_DECK = selected;
      }, fixture);
      await $('.dropzone').click();
      await $('[role="dialog"]').waitForExist({ timeout: 30000 });
      let targets;
      try { await browser.waitUntil(async () => {
        try {
          const response = await fetch(`http://127.0.0.1:${process.env.KOTOBA_E2E_DEBUG_PORT}/json`);
          targets = await response.json();
          return targets.some(target => target.type === 'page');
        } catch { return false; }
      }, { timeout: 15000, interval: 250, timeoutMsg: 'WebView2 debugging endpoint did not become available' }); }
      catch (error) {
        const diagnostics = execFileSync('powershell.exe', ['-NoProfile', '-Command', "$profilePath = $env:WEBVIEW2_USER_DATA_FOLDER; Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | Where-Object { $_.CommandLine -like ('*' + $profilePath + '*') } | ForEach-Object { if ($_.CommandLine -match '--remote-debugging-port[= ]\\d+') { $Matches[0] } else { 'no remote debugging argument' } }"], { encoding: 'utf8' });
        console.error(`WebView2 debug port ${process.env.KOTOBA_E2E_DEBUG_PORT}; matching process arguments: ${diagnostics || '(none)'}`);
        throw error;
      }
      const page = targets.find(target => target.type === 'page' && target.url.includes('index.html')) ?? targets.find(target => target.type === 'page');
      assert.ok(page, 'WebView2 debugging target is available');
      const socket = new WebSocket(page.webSocketDebuggerUrl);
      await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = reject; });
      let sequence = 0;
      const command = (method, params) => new Promise((resolve, reject) => {
        const id = ++sequence;
        const onMessage = event => {
          const response = JSON.parse(event.data);
          if (response.id !== id) return;
          socket.removeEventListener('message', onMessage);
          response.error ? reject(new Error(response.error.message)) : resolve(response.result);
        };
        socket.addEventListener('message', onMessage);
        socket.send(JSON.stringify({ id, method, params }));
      });
      const key = async (name, code, modifiers = 0) => {
        const params = { key: name, code: name, windowsVirtualKeyCode: code, nativeVirtualKeyCode: code, modifiers };
        await command('Input.dispatchKeyEvent', { ...params, type: 'keyDown' });
        await command('Input.dispatchKeyEvent', { ...params, type: 'keyUp' });
      };
      const pressEnter = async () => {
        await command('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13, text: '\r' });
        await command('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 });
      };
      const focus = () => browser.execute(() => ({ label: document.activeElement.getAttribute('aria-label'), text: document.activeElement.textContent.trim(), inside: !!document.activeElement.closest('[role="dialog"]') }));
      assert.equal((await focus()).label, 'Cancelar');
      await key('Tab', 9);
      assert.equal((await focus()).label, 'Lectura');
      for (const label of ['Significado', 'Kanji', 'Audio']) {
        await key('Tab', 9);
        assert.equal((await focus()).label, label);
      }
      await key('Tab', 9);
      assert.equal((await focus()).text, 'Campos avanzados (opcionales)');
      await pressEnter();
      for (const label of ['Glosa de kanji', 'UID', 'Etiquetas', 'Lección', 'Subapartado', 'Carpeta de medios']) {
        await key('Tab', 9);
        assert.deepEqual([(await focus()).label, (await focus()).inside], [label, true]);
      }
      await key('Tab', 9);
      assert.equal((await focus()).text, 'Elegir carpeta…');
      await key('Tab', 9);
      assert.equal((await focus()).text, 'Cancelar');
      await key('Tab', 9);
      assert.equal((await focus()).text, 'Importar mazo');
      await key('Tab', 9);
      assert.equal((await focus()).label, 'Cancelar');
      await key('Tab', 9);
      assert.equal((await focus()).label, 'Lectura');
      await key('Tab', 9, 8);
      assert.equal((await focus()).label, 'Cancelar');
      await key('Tab', 9, 8);
      assert.equal((await focus()).text, 'Importar mazo');
      await key('Tab', 9);
      assert.equal((await focus()).label, 'Cancelar');
      await key('Escape', 27);
      await browser.waitUntil(async () => !(await $('[role="dialog"]').isExisting()));
      assert.equal(await browser.execute(() => document.activeElement.classList.contains('dropzone')), true);
      await $('.dropzone').click();
      await $('[role="dialog"]').waitForExist({ timeout: 30000 });
      const confirm = await $('button*=Importar mazo');
      await confirm.waitForEnabled({ timeout: 30000 });
      await key('Tab', 9);
      await key('Home', 36);
      await key('ArrowDown', 40);
      await key('Tab', 9);
      await key('Home', 36);
      await key('ArrowDown', 40);
      await key('ArrowDown', 40);
      await key('Tab', 9);
      await key('Home', 36);
      assert.deepEqual(await browser.execute(() => ['Lectura', 'Kanji', 'Significado'].map(label => document.querySelector(`select[aria-label="${label}"]`).value)), ['0', '', '1']);
      for (let i = 0; i < 20 && (await focus()).text !== 'Importar mazo'; i++) await key('Tab', 9);
      assert.equal((await focus()).text, 'Importar mazo');
      await pressEnter();
      socket.close();
      const start = await $('button*=Empezar a repasar');
      await start.waitForDisplayed({ timeout: 30000 });
      await start.click();
      await $('button*=Ajustes').click();
      const alternate = await $('button=Alternar');
      await alternate.waitForDisplayed({ timeout: 30000 });
      await alternate.click();
      await browser.waitUntil(async () => (await alternate.getAttribute('aria-pressed')) === 'true');
      const save = await $('button=Guardar cambios');
      await save.click();
      await browser.waitUntil(async () => {
        const settings = await browser.executeAsync(async (done) => {
          try { done(await window.__TAURI__.core.invoke('get_settings')); }
          catch (error) { done({ error: String(error) }); }
        });
        return settings.direction_mode === 'alternate';
      }, { timeout: 30000, timeoutMsg: 'Direction setting was not persisted' });
      await $('button=Practicar').click();
      const input = await $('.answer-input');
      await input.waitForDisplayed({ timeout: 30000 });
      const prompt = await $('.prompt-jp');
      assert.equal(await prompt.getText(), 'ねこ');
      await input.setValue('cat');
      await $('button[type="submit"]').click();
      await $('.feedback.ok').waitForDisplayed({ timeout: 30000 });
      await assertHidden();
    } else {
      const progress = await $('button*=Progreso');
      await progress.waitForDisplayed({ timeout: 30000 });
      await progress.click();
      const row = await $('.history-table tbody tr');
      await row.waitForDisplayed({ timeout: 30000 });
      assert.match(await row.getText(), /ねこ/);
      assert.match(await row.getText(), /cat/);
      assert.match(await row.getText(), /Acierto/);
      const backup = await browser.executeAsync(async (destination, done) => {
        try { done(await window.__TAURI__.core.invoke('export_backup', { destination })); }
        catch (error) { done({ error: String(error) }); }
      }, process.env.KOTOBA_E2E_PROFILE);
      assert.equal(typeof backup, 'string', JSON.stringify(backup));
      await assertHidden();
    }
  });
});
