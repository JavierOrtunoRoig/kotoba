import React from 'react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
const mocks = vi.hoisted(() => ({ next: vi.fn(), stats: vi.fn() }));
vi.mock('./api', async (original) => ({ ...(await original()), api: { nextChallenge: mocks.next, getStats: mocks.stats } }));
vi.mock('./audio', () => ({ playAudio: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
import PracticePanel from './PracticePanel';
const settings = { language: 'es', audio_autoplay: false, new_per_day: 0, include_patterns: false };
const stats = { new_available: 2, new_today: 0, new_per_day: 0, next_due_seconds: null };
beforeEach(() => { mocks.next.mockReset().mockResolvedValue(null); mocks.stats.mockReset().mockResolvedValue(stats); });
afterEach(cleanup);
it('explains disabled new words and opens settings', async () => {
  const open = vi.fn(); render(<PracticePanel settings={settings} onRefresh={vi.fn()} onSettings={open} />);
  expect(await screen.findByText(/Nuevas por día.*0/)).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: /Ajustes/ })); expect(open).toHaveBeenCalled();
});
it('explains the spent allowance until tomorrow', async () => {
  mocks.stats.mockResolvedValue({ ...stats, new_per_day: 2, new_today: 2 });
  render(<PracticePanel settings={settings} onRefresh={vi.fn()} onSettings={vi.fn()} />);
  expect(await screen.findByText(/mañana/)).toBeTruthy();
});
it('shows a future review when no new words remain', async () => {
  mocks.stats.mockResolvedValue({ ...stats, new_available: 0, next_due_seconds: 3600 });
  render(<PracticePanel settings={settings} onRefresh={vi.fn()} onSettings={vi.fn()} />);
  expect(await screen.findByText(/próxima palabra vence/)).toBeTruthy();
});
it('refreshes persisted availability on retry', async () => {
  mocks.stats.mockResolvedValueOnce(stats).mockResolvedValueOnce({ ...stats, new_available: 0, next_due_seconds: 3600 });
  render(<PracticePanel settings={settings} onRefresh={vi.fn()} onSettings={vi.fn()} />);
  await screen.findByText(/Nuevas por día.*0/); fireEvent.click(screen.getByText('Reintentar'));
  expect(await screen.findByText(/próxima palabra vence/)).toBeTruthy();
});

it('rechecks when inclusion settings change', async () => {
  mocks.stats.mockResolvedValueOnce({ ...stats, total_items: 1, new_available: 0 }).mockResolvedValueOnce(stats);
  const { rerender } = render(<PracticePanel settings={settings} onRefresh={vi.fn()} onSettings={vi.fn()} />);
  expect(await screen.findByText(/ajustes actuales/)).toBeTruthy();
  rerender(<PracticePanel settings={{ ...settings, include_patterns: true }} onRefresh={vi.fn()} onSettings={vi.fn()} />);
  expect(await screen.findByText(/Nuevas por día.*0/)).toBeTruthy();
});

it('clears stale actions when retry fails', async () => {
  mocks.next.mockResolvedValueOnce(null).mockRejectedValueOnce(new Error('offline'));
  render(<PracticePanel settings={settings} onRefresh={vi.fn()} onSettings={vi.fn()} />);
  await screen.findByText(/Nuevas por día.*0/); fireEvent.click(screen.getByText('Reintentar'));
  expect(await screen.findByText(/offline/)).toBeTruthy();
  expect(screen.queryByText('Ir a Ajustes')).toBeNull();
});
