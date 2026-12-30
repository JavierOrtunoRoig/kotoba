import React from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ ask: vi.fn(), open: vi.fn(), save: vi.fn() }));
vi.mock('@tauri-apps/plugin-autostart', () => ({ enable: vi.fn(), disable: vi.fn(), isEnabled: vi.fn() }));
vi.mock('./ImportPanel', () => ({ default: () => null }));
vi.mock('./PracticePanel', () => ({ default: () => <div>Practice content</div> }));
vi.mock('./StatsPanel', () => ({ default: () => null }));
vi.mock('./updates', () => ({ findUpdate: vi.fn(), installUpdate: vi.fn() }));
vi.mock('./api', () => ({ api: {
  bootstrap: vi.fn(), updateSettings: vi.fn(),
  ankiSelection: vi.fn().mockResolvedValue(null), ankiLastResult: vi.fn().mockResolvedValue(null),
  ankiConflicts: vi.fn().mockResolvedValue([]), ankiCollisions: vi.fn().mockResolvedValue([]),
} }));
import { ask } from '@tauri-apps/plugin-dialog';
import { api } from './api';
import MainApp from './MainApp';

afterEach(cleanup);
it('previews, discards and saves appearance consistently with persisted settings', async () => {
  let dark = false;
  const listeners = new Set();
  window.matchMedia = () => ({ get matches() { return dark; }, addEventListener: (_, fn) => listeners.add(fn), removeEventListener: (_, fn) => listeners.delete(fn) });
  let saved = { language: 'es', theme: 'auto', font_scale: 100, interval_min_minutes: 5, interval_max_minutes: 10 };
  api.bootstrap.mockImplementation(async () => ({ item_count: 1, dev_build: true, settings: { ...saved }, stats: { due_now: 0, new_available: 0 } }));
  api.updateSettings.mockImplementation(async value => { saved = { ...value }; return { ...saved }; });
  const appearance = () => [document.documentElement.dataset.theme, document.documentElement.style.getPropertyValue('--ui-scale')];
  const app = render(<MainApp />);
  await screen.findByText('Practice content');
  fireEvent.click(screen.getByRole('button', { name: 'Ajustes' }));
  fireEvent.click(screen.getByRole('button', { name: 'Oscuro' }));
  fireEvent.change(screen.getByRole('slider', { name: 'Tamaño de la interfaz' }), { target: { value: '120' } });
  expect(appearance()).toEqual(['dark', '1.2']);
  expect([saved.theme, saved.font_scale]).toEqual(['auto', 100]);
  ask.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Practicar' })));
  expect(appearance()).toEqual(['dark', '1.2']);
  expect(screen.getByText('Hay cambios sin guardar.')).toBeTruthy();
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Practicar' })));
  expect(ask).toHaveBeenCalledTimes(2);
  expect(appearance()).toEqual(['light', '1']);
  act(() => { dark = true; listeners.forEach(fn => fn()); });
  expect(appearance()).toEqual(['dark', '1']);
  fireEvent.click(screen.getByRole('button', { name: 'Ajustes' }));
  fireEvent.click(screen.getByRole('button', { name: 'Claro' }));
  fireEvent.change(screen.getByRole('slider', { name: 'Tamaño de la interfaz' }), { target: { value: '110' } });
  fireEvent.click(screen.getByRole('button', { name: 'Guardar cambios' }));
  await waitFor(() => expect([saved.theme, saved.font_scale]).toEqual(['light', 110]));
  await waitFor(() => expect(screen.getByText('Todo guardado.')).toBeTruthy());
  fireEvent.click(screen.getByRole('button', { name: 'Practicar' }));
  expect(appearance()).toEqual(['light', '1.1']);
  expect(ask).toHaveBeenCalledTimes(2);
  app.unmount();
  render(<MainApp />);
  await screen.findByText('Practice content');
  expect(appearance()).toEqual(['light', '1.1']);
  expect([saved.theme, saved.font_scale]).toEqual(['light', 110]);
});
