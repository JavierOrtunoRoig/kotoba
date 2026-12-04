import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { spawn, spawnSync } from 'node:child_process';
import { createServer } from 'node:net';
import { createServer as createHttpServer } from 'node:http';

if (process.platform !== 'win32') throw new Error('Desktop E2E requires Windows');
const profile = mkdtempSync(join(tmpdir(), 'kotoba-e2e-'));
const target = resolve('src-tauri/target/e2e');
let child;
let interrupted = false;
let fakeAnki;
function stop() {
  interrupted = true;
  if (child?.pid) spawnSync('taskkill', ['/pid', String(child.pid), '/t', '/f'], { stdio: 'ignore' });
}
process.on('SIGINT', stop);
process.on('SIGTERM', stop);
function run(args, env) {
  if (interrupted) throw new Error('Desktop E2E interrupted');
  return new Promise((resolveRun, reject) => {
    child = spawn('npm.cmd', args, { stdio: 'inherit', env, shell: true });
    child.once('error', reject);
    child.once('exit', (code, signal) => {
      child = undefined;
      if (code === 0 && !interrupted) resolveRun();
      else reject(new Error(`npm failed (exit ${code}, signal ${signal ?? 'none'})`));
    });
  });
}
try {
  let ankiUnavailable = false;
  let mediaUnavailable = false;
  let ankiMode = 'normal';
  let holdNextSnapshot = false;
  let finishSnapshot;
  fakeAnki = createHttpServer((request, response) => {
    if (request.url === '/hold-snapshot') {
      holdNextSnapshot = true;
      response.end();
      return;
    }
    if (request.url === '/snapshot-held') {
      response.end(finishSnapshot ? 'yes' : 'no');
      return;
    }
    if (request.url === '/release-snapshot') {
      holdNextSnapshot = false;
      finishSnapshot?.();
      finishSnapshot = undefined;
      response.end();
      return;
    }
    if (request.url === '/media-fail' || request.url === '/media-ok') {
      mediaUnavailable = request.url === '/media-fail';
      response.end('ok');
      return;
    }
    if (request.url === '/conflict' || request.url === '/mapping' || request.url === '/collision' || request.url === '/empty' || request.url === '/added') {
      ankiMode = request.url.slice(1);
      response.end('ok');
      return;
    }
    if (request.url === '/offline' || request.url === '/online') {
      ankiUnavailable = request.url === '/offline';
      if (!ankiUnavailable) ankiMode = 'normal';
      response.end('ok');
      return;
    }
    if (ankiUnavailable) {
      response.writeHead(503).end();
      return;
    }
    let body = '';
    request.on('data', (chunk) => { body += chunk; });
    request.on('end', () => {
      const { action } = JSON.parse(body);
      const results = {
        version: 6,
        getActiveProfile: 'Japanese',
        deckNames: ['Japanese', 'Japanese::Lesson 1'],
        findCards: [101, 102],
        cardsInfo: [
          { cardId: 101, note: 201, deckName: 'Japanese::Lesson 1' },
          { cardId: 102, note: 202, deckName: 'Japanese' },
        ],
        notesInfo: [
          { noteId: 201, modelName: 'Basic', tags: ['animal'], fields: { Front: { value: 'いぬ', order: 0 }, Back: { value: 'dog', order: 1 }, Audio: { value: '[sound:voice.mp3]', order: 2 } } },
          { noteId: 202, modelName: 'Basic', tags: [], fields: { Front: { value: 'ねこ', order: 0 }, Back: { value: 'cat', order: 1 }, Audio: { value: '[sound:voice.mp3]', order: 2 } } },
        ],
        modelNamesAndIds: { Basic: 123 },
        retrieveMediaFile: mediaUnavailable ? false : Buffer.from('audio').toString('base64'),
      };
      if (ankiMode === 'empty') {
        results.findCards = [];
        results.cardsInfo = [];
        results.notesInfo = [];
      }
      if (ankiMode === 'added') {
        results.findCards = [104];
        results.cardsInfo = [{ cardId: 104, note: 204, deckName: 'Japanese' }];
        results.notesInfo = [{ noteId: 204, modelName: 'Basic', tags: [], fields: { Front: { value: 'とり', order: 0 }, Back: { value: 'bird', order: 1 }, Audio: { value: '[sound:voice.mp3]', order: 2 } } }];
      }
      if (ankiMode === 'conflict' || ankiMode === 'mapping' || ankiMode === 'collision') {
        results.findCards.push(103);
        results.cardsInfo.push({ cardId: 103, note: 203, deckName: 'Japanese::Lesson 1' });
        results.notesInfo.push({ ...results.notesInfo[0], noteId: 203, tags: ['different'] });
      }
      if (ankiMode === 'mapping' || ankiMode === 'collision') {
        results.notesInfo = results.notesInfo.map((note) => ({ ...note, fields: { ...note.fields, Extra: { value: '', order: 3 } } }));
      }
      if (ankiMode === 'collision') {
        results.notesInfo[2].fields = { ...results.notesInfo[2].fields, Front: { value: 'ねこ', order: 0 }, Back: { value: 'cat', order: 1 } };
      }
      const send = () => {
        response.setHeader('Content-Type', 'application/json');
        response.end(JSON.stringify(action in results ? { result: results[action], error: null } : { result: null, error: `Unexpected action: ${action}` }));
      };
      if (holdNextSnapshot && action === 'findCards') {
        holdNextSnapshot = false;
        finishSnapshot = send;
        response.once('close', () => { finishSnapshot = undefined; });
        return;
      }
      send();
    });
  });
  await new Promise((resolveListen, reject) => fakeAnki.once('error', reject).listen(0, '127.0.0.1', resolveListen));
  const port = await new Promise((resolvePort, reject) => {
    const server = createServer();
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const selected = server.address().port;
      server.close((error) => error ? reject(error) : resolvePort(selected));
    });
  });
  const debugPort = await new Promise((resolvePort, reject) => {
    const server = createServer();
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const selected = server.address().port;
      server.close((error) => error ? reject(error) : resolvePort(selected));
    });
  });
  const env = { ...process.env, CARGO_TARGET_DIR: target, KOTOBA_E2E_TARGET: target };
  const e2eConfig = JSON.parse(readFileSync('src-tauri/tauri.e2e.conf.json', 'utf8').replace(/^\uFEFF/, ''));
  e2eConfig.app.windows[0].additionalBrowserArgs = `--remote-debugging-port=${debugPort} --remote-allow-origins=*`;
  const generatedConfig = join(profile, 'tauri.e2e.conf.json');
  writeFileSync(generatedConfig, JSON.stringify(e2eConfig));
  await run(['run', 'tauri', '--', 'build', '--debug', '--no-bundle', '--features', 'tauri-plugin-wdio-webdriver,tauri-plugin-wdio', '--config', generatedConfig], { ...env, VITE_KOTOBA_E2E: '1' });
  Object.assign(env, { APPDATA: profile, LOCALAPPDATA: profile, WEBVIEW2_USER_DATA_FOLDER: join(profile, 'webview'), KOTOBA_E2E_PROFILE: profile, KOTOBA_E2E_PORT: String(port), KOTOBA_E2E_ANKI_URL: `http://127.0.0.1:${fakeAnki.address().port}` });
  for (const phase of ['sample', 'anki-first', 'import', 'history', 'appearance', 'appearance-restart', 'restore', 'anki', 'widget']) {
    // Widget windows must share WebView2 options with the main window. Rebuild
    // without the import-only debugging argument before testing the widget.
    if (phase === 'widget') await run(['run', 'tauri', '--', 'build', '--debug', '--no-bundle', '--features', 'tauri-plugin-wdio-webdriver,tauri-plugin-wdio', '--config', 'src-tauri/tauri.e2e.conf.json'], { ...env, VITE_KOTOBA_E2E: '1' });
    console.log(`\nDesktop E2E phase: ${phase}`);
    const firstProfile = join(profile, phase === 'widget' ? 'widget' : phase === 'sample' ? 'sample' : phase === 'restore' ? 'restore' : 'first-run');
    if (phase === 'anki-first' || phase === 'widget' || phase === 'restore' || phase === 'sample') mkdirSync(firstProfile, { recursive: true });
    const phaseEnv = phase === 'anki-first' || phase === 'widget' || phase === 'restore' || phase === 'sample'
      ? { ...env, APPDATA: firstProfile, LOCALAPPDATA: firstProfile, KOTOBA_E2E_PROFILE: firstProfile, WEBVIEW2_USER_DATA_FOLDER: join(firstProfile, 'webview') }
      : { ...env };
    if (phase === 'import' || phase === 'sample') phaseEnv.KOTOBA_E2E_DEBUG_PORT = String(debugPort);
    if (phase === 'restore') {
      const backup = readdirSync(profile).find((name) => name.startsWith('kotoba-backup-'));
      if (!backup) throw new Error('Review phase did not create a backup');
      phaseEnv.KOTOBA_E2E_BACKUP = join(profile, backup);
      phaseEnv.KOTOBA_E2E_INVALID_BACKUP = firstProfile;
    }
    await run(['exec', '--', 'wdio', 'run', 'wdio.conf.js'], { ...phaseEnv, KOTOBA_E2E_PHASE: phase, KOTOBA_E2E_STARTED: String(Date.now()) });
  }
} catch (error) {
  for (const phaseProfile of [profile, join(profile, 'first-run'), join(profile, 'widget')]) {
    const logs = join(phaseProfile, 'logs');
    if (existsSync(logs)) {
      for (const file of readdirSync(logs, { withFileTypes: true })) {
        if (file.isFile()) console.error(`\n--- ${join(logs, file.name)} ---\n${readFileSync(join(logs, file.name), 'utf8').slice(-16384)}`);
      }
    }
  }
  throw error;
} finally {
  if (child?.pid) stop();
  if (fakeAnki) await new Promise((resolveClose) => fakeAnki.close(resolveClose));
  rmSync(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 500 });
}
