import React, { useState } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { open } from '@tauri-apps/plugin-dialog';
import MappingDialog from './MappingDialog';

vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
afterEach(() => { cleanup(); vi.resetAllMocks(); });

const inspection = { kind: 'txt', deck_name: 'Deck', total_notes: 1, columns: ['Front', 'Back'], sample: [], suggested: null, note_types: [], media_folder: null };

function Harness({ onImport = () => {}, busy = false }) {
  const [trigger, setTrigger] = useState(null);
  return <><button onClick={event => setTrigger(event.currentTarget)}>Open mapping</button>
    {trigger && <MappingDialog inspection={inspection} language="es" busy={busy} returnFocus={trigger} onCancel={() => setTrigger(null)} onImport={onImport} />}</>;
}

it('keeps the dialog open while importing', () => {
  render(<Harness busy />);
  const trigger = screen.getByText('Open mapping');
  fireEvent.click(trigger);
  fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
  expect(screen.getByRole('dialog')).toBeTruthy();
  expect(screen.getAllByText('Cancelar')[0].disabled).toBe(true);
});

it('enters the dialog, traps tab at both ends, and restores focus on Escape', () => {
  render(<Harness />);
  const trigger = screen.getByText('Open mapping');
  trigger.focus();
  fireEvent.click(trigger);
  const dialog = screen.getByRole('dialog');
  const close = within(dialog).getAllByRole('button', { name: 'Cancelar' })[0];
  expect(document.activeElement).toBe(close);
  fireEvent.keyDown(close, { key: 'Tab', shiftKey: true });
  const cancel = within(dialog).getAllByRole('button', { name: 'Cancelar' })[1];
  expect(document.activeElement).toBe(cancel);
  fireEvent.keyDown(cancel, { key: 'Tab' });
  expect(document.activeElement).toBe(close);
  fireEvent.keyDown(close, { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(document.activeElement).toBe(trigger);
});

it('keeps mapping open while the native folder picker handles Escape', async () => {
  let resolvePicker;
  open.mockImplementation(() => new Promise(resolve => { resolvePicker = resolve; }));
  render(<Harness />);
  fireEvent.click(screen.getByText('Open mapping'));
  fireEvent.click(screen.getByRole('button', { name: 'Elegir carpeta…' }));
  fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
  expect(screen.getByRole('dialog')).toBeTruthy();
  await act(async () => resolvePicker(null));
  fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('restores focus when the visible Cancel button is clicked', () => {
  render(<Harness />);
  const trigger = screen.getByText('Open mapping');
  fireEvent.click(trigger);
  fireEvent.click(screen.getAllByRole('button', { name: 'Cancelar' })[1]);
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(document.activeElement).toBe(trigger);
});

it('requires reading and meaning and submits the selected mapping', () => {
  const onImport = vi.fn();
  render(<Harness onImport={onImport} />);
  fireEvent.click(screen.getByText('Open mapping'));
  const confirm = screen.getByRole('button', { name: 'Importar mazo' });
  expect(confirm.disabled).toBe(true);
  fireEvent.change(screen.getByLabelText('Lectura'), { target: { value: '0' } });
  fireEvent.change(screen.getByLabelText('Significado'), { target: { value: '0' } });
  expect(confirm.disabled).toBe(true);
  fireEvent.change(screen.getByLabelText('Significado'), { target: { value: '1' } });
  expect(confirm.disabled).toBe(false);
  fireEvent.click(confirm);
  expect(onImport).toHaveBeenCalledWith(expect.objectContaining({ txt: expect.objectContaining({ reading: 0, meaning: 1 }) }));
});

it('previews actual values and follows changes to the chosen columns', () => {
  render(<MappingDialog language="es" inspection={{ ...inspection, sample: [['ねこ', 'gato'], ['いぬ', 'perro']], suggested: { reading: 0, meaning: 1 } }} />);
  expect(screen.getByText('ねこ')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Siguiente ejemplo' }));
  expect(screen.getByText('perro')).toBeTruthy();
  fireEvent.change(screen.getByLabelText('Significado'), { target: { value: '' } });
  expect(screen.queryByText('perro')).toBeNull();
});

it('returns focus to retry after an import failure and describes the reading field', () => {
  const props = { language: 'en', inspection: { ...inspection, suggested: { reading: 0, meaning: 1 } } };
  const { rerender } = render(<MappingDialog {...props} />);
  const reading = screen.getByRole('combobox', { name: 'Reading', description: /Kana pronunciation/ });
  expect(reading).toBeTruthy();
  rerender(<MappingDialog {...props} busy />);
  expect(document.activeElement).toBe(screen.getByRole('dialog'));
  rerender(<MappingDialog {...props} error="Failed" />);
  expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Import deck' }));
});
