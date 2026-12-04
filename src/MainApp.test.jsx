import React from 'react';
import { it, expect, vi } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@testing-library/react';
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

import { api } from './api';
it('recovers from a startup failure without overlapping retries', async () => {
  let resolveRetry;
  api.bootstrap.mockReset().mockRejectedValueOnce('library unavailable').mockImplementationOnce(() => new Promise(resolve => { resolveRetry = resolve; }));
  render(<MainApp />);
  expect(await screen.findByText(/library unavailable/)).toBeTruthy();
  const retry = screen.getByRole('button', { name: /reintentar/i });
  retry.focus();
  fireEvent.click(retry);
  expect(screen.queryByRole('button', { name: /reintentar/i })).toBeNull();
  expect(api.bootstrap).toHaveBeenCalledTimes(2);
  resolveRetry({ item_count: 0, dev_build: true, settings: { language: 'es', theme: 'auto', font_scale: 1 } });
  expect(await screen.findByText('Onboarding import')).toBeTruthy();
  cleanup();
});

it('keeps retry available after another failure and opens practice when the library loads', async () => {
  api.bootstrap.mockReset()
    .mockRejectedValueOnce('first failure')
    .mockRejectedValueOnce('second failure')
    .mockResolvedValueOnce({ item_count: 1, dev_build: true, settings: { language: 'es', theme: 'auto', font_scale: 1 }, stats: { due_now: 0, new_available: 0 } });
  render(<MainApp />);
  expect(await screen.findByText('first failure')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: /reintentar/i }));
  expect(await screen.findByText('second failure')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: /reintentar/i }));
  expect(await screen.findByText('Practice')).toBeTruthy();
  expect(api.bootstrap).toHaveBeenCalledTimes(3);
  cleanup();
});
