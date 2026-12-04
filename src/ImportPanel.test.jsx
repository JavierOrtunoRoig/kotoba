import React from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { open } from '@tauri-apps/plugin-dialog';
import { api } from './api';
import ImportPanel from './ImportPanel';

vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('./api', () => ({ api: { inspectImport: vi.fn() } }));
afterEach(() => { cleanup(); vi.resetAllMocks(); });

it('returns focus to Retry after a failed inspection is retried and mapping is cancelled', async () => {
  open.mockResolvedValue('deck.txt');
  api.inspectImport.mockRejectedValueOnce('Invalid deck').mockResolvedValueOnce({
    kind: 'txt', deck_name: 'Deck', total_notes: 1, columns: ['Front', 'Back'],
    sample: [], suggested: null, note_types: [], media_folder: null,
  });
  render(<ImportPanel language="es" onImported={() => {}} onConnectAnki={() => {}} />);
  fireEvent.click(screen.getByRole('button', { name: /Elegir archivo/ }));
  const retry = await screen.findByRole('button', { name: 'Reintentar' });
  retry.focus();
  fireEvent.click(retry);
  const dialog = await screen.findByRole('dialog');
  fireEvent.keyDown(dialog, { key: 'Escape' });
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(document.activeElement).toBe(retry);
});
