import { resolve } from 'node:path';
if (!process.env.KOTOBA_E2E_PROFILE || !['import', 'history', 'appearance', 'appearance-restart', 'restore', 'anki', 'anki-first', 'widget', 'sample'].includes(process.env.KOTOBA_E2E_PHASE)) {
  throw new Error('Run npm run test:e2e:windows to create an isolated test profile');
}
export const config = {
  runner: 'local',
  specs: [process.env.KOTOBA_E2E_PHASE === 'sample' ? './e2e/sample.spec.js' : process.env.KOTOBA_E2E_PHASE.startsWith('appearance') ? './e2e/appearance.spec.js' : process.env.KOTOBA_E2E_PHASE === 'widget' ? './e2e/widget.spec.js' : process.env.KOTOBA_E2E_PHASE === 'restore' ? './e2e/restore.spec.js' : process.env.KOTOBA_E2E_PHASE.startsWith('anki') ? './e2e/anki.spec.js' : './e2e/review.spec.js'],
  maxInstances: 1,
  outputDir: resolve(process.env.KOTOBA_E2E_PROFILE, 'logs'),
  capabilities: [{ browserName: 'tauri' }],
  services: [['@wdio/tauri-service', {
    appBinaryPath: resolve(process.env.KOTOBA_E2E_TARGET, 'debug/kotoba.exe'),
    driverProvider: 'embedded',
    embeddedPort: Number(process.env.KOTOBA_E2E_PORT),
    captureBackendLogs: true,
  }]],
  framework: 'mocha',
  reporters: ['spec'],
  mochaOpts: { timeout: 240000 },
  logLevel: 'info',
};
