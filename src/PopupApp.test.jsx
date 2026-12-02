import React from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

const mocks = vi.hoisted(() => ({ listeners: {}, next: vi.fn(), submit: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async (name, fn) => { mocks.listeners[name] = fn; return () => {}; } }));
vi.mock('./api', async (importOriginal) => {
  const actual = await importOriginal();
  return { ...actual, api: { nextChallenge: mocks.next, submitAnswer: mocks.submit, getSettings: vi.fn().mockResolvedValue(null), getStats: vi.fn().mockResolvedValue({ next_due_seconds: null }) } };
});
vi.mock('./audio', () => ({ playAudio: vi.fn() }));
import PopupApp from './PopupApp';

const challenge = (id, meaning) => ({ direction: 'es_to_jp', item: { id, meaning, reading: 'ねこ', has_audio: false } });
const result = { correct: true, meaning: 'cat', xp_gained: 0, unlocked: [], has_audio: false };
const refresh = () => mocks.listeners['challenge:show']({});

beforeEach(() => { mocks.listeners = {}; mocks.next.mockReset(); mocks.submit.mockReset(); });
afterEach(cleanup);

describe('scheduled challenge refresh', () => {
  it('preserves the answer and feedback in an active widget until advancing', async () => {
    mocks.next.mockResolvedValueOnce(challenge(1, 'cat')).mockResolvedValueOnce(challenge(2, 'dog'));
    mocks.submit.mockResolvedValue(result);
    render(<PopupApp variant="widget" />);
    const input = await screen.findByRole('textbox');
    fireEvent.change(input, { target: { value: 'neko' } });
    await waitFor(() => expect(mocks.listeners['challenge:show']).toBeDefined());
    refresh();
    expect(screen.getByRole('textbox').value).toBe('neko');
    expect(screen.getByText('cat')).toBeTruthy();
    fireEvent.submit(input.closest('form'));
    await screen.findByText('Correcto');
    refresh();
    expect(screen.getByText('Correcto')).toBeTruthy();
    expect(mocks.next).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByText('Siguiente'));
    expect(await screen.findByText('dog')).toBeTruthy();
  });

  it('refreshes an idle widget and continues after an uncertain submission failure', async () => {
    mocks.next.mockResolvedValueOnce(null).mockResolvedValueOnce(challenge(1, 'cat')).mockResolvedValueOnce(challenge(2, 'dog'));
    mocks.submit.mockRejectedValue(new Error('connection lost'));
    render(<PopupApp variant="widget" />);
    await screen.findByText('No hay palabras disponibles.');
    await waitFor(() => expect(mocks.listeners['challenge:show']).toBeDefined());
    refresh();
    const input = await screen.findByRole('textbox');
    fireEvent.change(input, { target: { value: 'neko' } });
    fireEvent.submit(input.closest('form'));
    await screen.findByRole('alert');
    expect(screen.getByRole('alert').textContent).toContain('No se pudo guardar el repaso.');
    refresh();
    expect(screen.getByRole('alert').textContent).toContain('connection lost');
    fireEvent.click(screen.getByText('Siguiente'));
    expect(await screen.findByText('dog')).toBeTruthy();
    expect(mocks.submit).toHaveBeenCalledTimes(1);
  });

  it('continues to refresh a popup on show', async () => {
    mocks.next.mockResolvedValueOnce(challenge(1, 'cat')).mockResolvedValueOnce(challenge(2, 'dog'));
    render(<PopupApp variant="popup" />);
    await screen.findByText('cat');
    await waitFor(() => expect(mocks.listeners['challenge:show']).toBeDefined());
    refresh();
    expect(await screen.findByText('dog')).toBeTruthy();
  });
});

