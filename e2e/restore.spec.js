import assert from 'node:assert/strict';

describe('restore from onboarding', () => {
  it('keeps onboarding usable after cancellation and invalid backup, then restores review history', async () => {
    const restore = await $('button=Restaurar copia');
    await restore.waitForDisplayed({ timeout: 30000 });
    await browser.execute(() => { window.confirm = () => true; });
    // No selected folder models cancelling the native folder picker.
    await restore.click();
    assert.equal(await $('.dropzone').isDisplayed(), true);

    await browser.execute((folder) => { window.__KOTOBA_E2E_BACKUP = folder; }, process.env.KOTOBA_E2E_INVALID_BACKUP);
    await restore.click();
    await $('.inline-error').waitForDisplayed({ timeout: 30000 });
    assert.equal(await $('.dropzone').isDisplayed(), true);

    await browser.execute((folder) => { window.__KOTOBA_E2E_BACKUP = folder; window.confirm = () => false; }, process.env.KOTOBA_E2E_BACKUP);
    await restore.click();
    assert.equal(await $('.dropzone').isDisplayed(), true);

    await browser.execute(() => { window.confirm = () => true; });
    await restore.click();
    const practice = await $('button=Practicar');
    await practice.waitForDisplayed({ timeout: 30000 });
    assert.equal(await practice.getAttribute('aria-current'), 'page');
    await $('button*=Progreso').click();
    const row = await $('.history-table tbody tr');
    await row.waitForDisplayed({ timeout: 30000 });
    assert.match(await row.getText(), /ねこ/);
    assert.match(await row.getText(), /cat/);
    assert.match(await row.getText(), /Acierto/);
  });
});
