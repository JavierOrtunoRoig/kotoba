import React from 'react';
import { it, expect, vi } from 'vitest';
import { render, screen, cleanup } from '@testing-library/react';
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ ask: vi.fn() }));
vi.mock('./api', () => ({ api: { bootstrap: vi.fn().mockResolvedValue({ item_count: 0, dev_build: true, settings: { language: 'es', theme: 'auto', font_scale: 1 } }) } }));
vi.mock('./appearance', () => ({ applyAppearance: vi.fn() }));
vi.mock('./ImportPanel', () => ({ default: () => <div>Onboarding import</div> }));
vi.mock('./PracticePanel', () => ({ default: () => <div>Practice</div> }));
vi.mock('./StatsPanel', () => ({ default: () => null }));
vi.mock('./SettingsPanel', () => ({ default: () => null }));
vi.mock('./updates', () => ({ findUpdate: vi.fn(), installUpdate: vi.fn() }));
import MainApp from './MainApp';
it('offers import onboarding for an empty library', async () => {
  render(<MainApp />); expect(await screen.findByText('Onboarding import')).toBeTruthy(); cleanup();
});
