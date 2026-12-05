import React from 'react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ ask: vi.fn(), open: vi.fn(), save: vi.fn() }));
vi.mock('@tauri-apps/plugin-autostart', () => ({ enable: vi.fn(), disable: vi.fn(), isEnabled: vi.fn() }));
vi.mock('./appearance', () => ({ applyAppearance: vi.fn() }));
vi.mock('./updates', () => ({ findUpdate: vi.fn(), installUpdate: vi.fn() }));
vi.mock('./MappingDialog', () => ({ default: ({ onImport }) => <button onClick={() => onImport({})}>Save reviewed mappings</button> }));
vi.mock('./api', () => ({ api: {
  ankiSelection: vi.fn(), ankiLastResult: vi.fn(), ankiConflicts: vi.fn(), ankiCollisions: vi.fn(),
  synchronizeAnki: vi.fn(), inspectAnkiMappings: vi.fn(), reviewAnkiMappings: vi.fn(), resolveAnkiConflict: vi.fn(),
} }));

import { api } from './api';
import SettingsPanel from './SettingsPanel';

const selection = { profile: 'Japanese', deck: 'Deck', decks: ['Deck'], types: [] };
const summary = { added: 0, updated: 0, retired: 0, pending: 0, audio_pending: 0, audio_conflicts: 0 };
const success = { time: '2026-01-02T10:00:00Z', last_success: '2026-01-02T10:00:00Z', successful_sync: true, summary };
const boot = { dev_build: true, settings: { language: 'en', theme: 'light', font_scale: 100, ankiconnect_enabled: true, interval_min_minutes: 5, interval_max_minutes: 10 } };

beforeEach(() => {
  vi.resetAllMocks();
  api.ankiSelection.mockResolvedValue(selection);
  api.ankiLastResult.mockResolvedValue(null);
  api.ankiConflicts.mockResolvedValue([]);
  api.ankiCollisions.mockResolvedValue([]);
});
afterEach(cleanup);

it('distinguishes an unrecorded success, success, offline failure and recovery', async () => {
  const view = render(<SettingsPanel boot={boot} onChanged={vi.fn()} onToast={vi.fn()} />);
  expect(await screen.findByText('No successful sync is recorded for this selection.')).toBeTruthy();
  view.unmount();

  api.ankiLastResult.mockResolvedValue(success);
  api.synchronizeAnki.mockImplementation(async () => {
    api.ankiLastResult.mockResolvedValue({ ...success, time: '2026-01-03T10:00:00Z', successful_sync: undefined, error: 'Cannot reach AnkiConnect' });
    throw new Error('Cannot reach AnkiConnect');
  });
  render(<SettingsPanel boot={boot} onChanged={vi.fn()} onToast={vi.fn()} />);
  expect((await screen.findByText(/Last successful sync:/)).textContent).toContain(new Date(success.time).toLocaleString('en'));
  expect(screen.getByText(/Sync succeeded/)).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Sync now' }));
  expect(await screen.findByText(/Could not connect. Check that Anki and AnkiConnect are running/)).toBeTruthy();
  expect(screen.getByText(/Last successful sync:/).textContent).toContain(new Date(success.time).toLocaleString('en'));
  expect(screen.getByRole('button', { name: 'Check connection' })).toBeTruthy();
  api.synchronizeAnki.mockImplementation(async () => { api.ankiLastResult.mockResolvedValue(success); return summary; });
  fireEvent.click(screen.getByRole('button', { name: 'Sync now' }));
  await waitFor(() => expect(screen.getByText(/Sync succeeded/)).toBeTruthy());
  expect(screen.queryByText(/Could not connect. Check that Anki/)).toBeNull();
});

it('routes missing audio to retry and clears its warning after recovery', async () => {
  api.ankiLastResult.mockResolvedValue({ ...success, summary: { ...summary, pending: 1, audio_pending: 1 } });
  api.synchronizeAnki.mockImplementation(async () => { api.ankiLastResult.mockResolvedValue(success); return summary; });
  render(<SettingsPanel boot={boot} onChanged={vi.fn()} onToast={vi.fn()} />);
  expect(await screen.findByText(/Use Sync now to retry/)).toBeTruthy();
  expect(screen.queryByText(/Some notes need attention/)).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Sync now' }));
  await waitFor(() => expect(screen.queryByText(/Use Sync now to retry/)).toBeNull());
});

it('explains unverified audio after selection changes and clears it on a successful sync', async () => {
  api.ankiLastResult.mockResolvedValue({ time: success.time, kind: 'import', unverified_audio_pending: true, summary });
  api.synchronizeAnki.mockImplementation(async () => { api.ankiLastResult.mockResolvedValue(success); return summary; });
  render(<SettingsPanel boot={boot} onChanged={vi.fn()} onToast={vi.fn()} />);
  expect(await screen.findByText(/An earlier check found pending audio/)).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Sync now' }));
  await waitFor(() => expect(screen.queryByText(/An earlier check found pending audio/)).toBeNull());
});

it('explains a wrong profile and preserves the last successful time', async () => {
  api.ankiLastResult.mockResolvedValue({ ...success, time: '2026-01-03T10:00:00Z', successful_sync: undefined, error: 'The active Anki profile changed. Confirm the correct profile before importing.' });
  render(<SettingsPanel boot={boot} onChanged={vi.fn()} onToast={vi.fn()} />);
  expect(await screen.findByText(/The active Anki profile has changed. Open the saved profile and check the connection/)).toBeTruthy();
  expect(screen.getByText(/Last successful sync:/).textContent).toContain(new Date(success.time).toLocaleString('en'));
  expect(screen.getByRole('button', { name: 'Check connection' })).toBeTruthy();
});

it('provides a recovery action when AnkiConnect responds with an HTTP error', async () => {
  api.ankiLastResult.mockResolvedValue({ ...success, successful_sync: undefined, error: 'AnkiConnect HTTP error' });
  render(<SettingsPanel boot={boot} onChanged={vi.fn()} onToast={vi.fn()} />);
  expect(await screen.findByText(/Could not connect. Check that Anki and AnkiConnect are running/)).toBeTruthy();
  expect(screen.getByRole('button', { name: 'Check connection' })).toBeTruthy();
});

it('does not claim that the profile changed when it cannot be identified', async () => {
  api.ankiLastResult.mockResolvedValue({ ...success, successful_sync: undefined, error: 'Cannot identify the active Anki profile' });
  render(<SettingsPanel boot={boot} onChanged={vi.fn()} onToast={vi.fn()} />);
  expect(await screen.findByText(/Cannot identify the active Anki profile/)).toBeTruthy();
  expect(screen.queryByText(/The active Anki profile has changed/)).toBeNull();
  expect(screen.getByText(/Check the connection and try again/)).toBeTruthy();
});

it('clears a manual error when a later scheduled sync succeeds', async () => {
  api.ankiLastResult.mockResolvedValue(success);
  api.synchronizeAnki.mockImplementation(async () => {
    api.ankiLastResult.mockResolvedValue({ ...success, time: '2026-01-03T10:00:00Z', successful_sync: undefined, error: 'Cannot reach AnkiConnect' });
    throw new Error('Cannot reach AnkiConnect');
  });
  render(<SettingsPanel boot={boot} onChanged={vi.fn()} onToast={vi.fn()} />);
  await screen.findByText(/Sync succeeded/);
  fireEvent.click(screen.getByRole('button', { name: 'Sync now' }));
  await screen.findByText(/Could not connect. Check that Anki/);
  api.ankiLastResult.mockResolvedValue({ ...success, time: '2026-01-04T10:00:00Z', last_success: '2026-01-04T10:00:00Z' });
  await waitFor(() => expect(screen.getByText(/Sync succeeded/)).toBeTruthy(), { timeout: 7000 });
  expect(screen.queryByText(/Cannot reach AnkiConnect/)).toBeNull();
  expect(screen.queryByText(/Could not connect. Check that Anki/)).toBeNull();
}, 10000);

it('does not present an import result as a successful sync', async () => {
  api.ankiLastResult.mockResolvedValue({ time: success.time, kind: 'import', summary: { ...summary, pending: 1, audio_pending: 1 } });
  render(<SettingsPanel boot={boot} onChanged={vi.fn()} onToast={vi.fn()} />);
  expect(await screen.findByText('No successful sync is recorded for this selection.')).toBeTruthy();
  expect(screen.getByText(/Connection status unknown/)).toBeTruthy();
  expect(screen.queryByText(/Last attempt:/)).toBeNull();
  expect(screen.getByText(/Use Sync now to retry/)).toBeTruthy();
});

it('opens mapping review for pending notes and removes the notice after saving', async () => {
  api.ankiLastResult.mockResolvedValue({ ...success, summary: { ...summary, pending: 1 } });
  api.inspectAnkiMappings.mockResolvedValue({ note_types: [] });
  api.reviewAnkiMappings.mockImplementation(async () => { api.ankiLastResult.mockResolvedValue(success); return summary; });
  render(<SettingsPanel boot={boot} onChanged={vi.fn()} onToast={vi.fn()} />);
  expect(await screen.findByText(/Some notes need attention/)).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Review mappings' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Save reviewed mappings' }));
  await waitFor(() => expect(screen.queryByText(/Some notes need attention/)).toBeNull());
});

it('lets the user choose a source and clears the conflict after resolution', async () => {
  const content = { reading: 'neko', meaning: 'cat', audio_file: null };
  const conflict = { item_id: 1, sources: [{ source_uid: 'one', content }, { source_uid: 'two', content: { ...content, meaning: 'feline' } }] };
  api.ankiConflicts.mockResolvedValue([conflict]);
  api.resolveAnkiConflict.mockImplementation(async () => { api.ankiConflicts.mockResolvedValue([]); });
  render(<SettingsPanel boot={boot} onChanged={vi.fn()} onToast={vi.fn()} />);
  const group = await screen.findByRole('group', { name: 'Source conflicts' });
  fireEvent.click(within(group).getAllByRole('radio')[0]);
  fireEvent.click(within(group).getByRole('button', { name: 'Use selected source' }));
  await waitFor(() => expect(screen.queryByRole('group', { name: 'Source conflicts' })).toBeNull());
  expect(api.resolveAnkiConflict).toHaveBeenCalledWith(conflict, 'one');
});
