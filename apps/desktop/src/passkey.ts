// A passkey asked for on the phone or on a security key: what its screen shows (`PasskeyCode.tsx`) and the order of the
// calls to the core. The core speaks to the device and tells each stage by the `nightmail` event; the secret never comes here, only the
// number of the draft it leaves. Pure controller (testable with `node --test`) and the React hook that says whether
// passkeys can be used now.
import { useEffect, useState } from 'react';
import { api } from './api.ts';
import type { PasskeyNotice } from './bindings/PasskeyNotice.ts';
import type { QrImage } from './bindings/QrImage.ts';
import { canSaveAgain } from './createProfile.ts';
import type { PasskeyDevices } from './bindings/PasskeyDevices.ts';
import type { PasskeyStage } from './bindings/PasskeyStage.ts';
import { errorCode } from './pending.ts';

export type PasskeyView =
  | { phase: 'opening' }
  /** `again`: the phone already answered one code and this is another. */
  | { phase: 'scan'; image: QrImage; again: boolean; notice: PasskeyNotice | null }
  | { phase: 'connecting' }
  | { phase: 'confirm' }
  /** Windows has its dialog open for the security key. */
  | { phase: 'key'; step: number; steps: number; label: string | null }
  | { phase: 'saving' }
  | { phase: 'failed'; error: unknown };

export const OPENING: PasskeyView = { phase: 'opening' };

/** What the screen shows after a stage of the core. */
export function withStage(view: PasskeyView, stage: PasskeyStage): PasskeyView {
  switch (stage.stage) {
    case 'qr':
      return { phase: 'scan', image: stage.image, again: view.phase !== 'opening', notice: null };
    case 'waiting':
      // The code stays: it is still good.
      return view.phase === 'scan' ? { ...view, notice: stage.notice } : view;
    case 'connecting':
      return { phase: 'connecting' };
    case 'confirm':
      return { phase: 'confirm' };
    case 'key':
      return { phase: 'key', step: stage.step, steps: stage.steps, label: stage.label };
  }
}

export interface PasskeyDeps {
  /** Asks the device; gives the number of the draft. */
  ask: () => Promise<number>;
  /** Saves the profile of that draft. */
  save: (draft: number) => Promise<void>;
  cancel: () => Promise<void>;
  discard: (draft: number) => Promise<void>;
  /** The stages, until what it returns is called. */
  listen: (stage: (stage: PasskeyStage) => void) => Promise<() => void>;
  show: (view: PasskeyView) => void;
  /** Saved. */
  done: () => void;
  /** Back to the name and the password: with nothing to say (`null`, the user said no), or with why they do not serve. */
  back: (error: unknown) => void;
}

export interface PasskeyRequest {
  /** Starts, or tries again after a failure: only saving, if the device had already answered. */
  start(): Promise<void>;
  /** The screen goes: the request ends, its draft is dropped, and whatever arrives later does nothing. */
  stop(): void;
}

/** The last cancellation sent. The next request waits for it, or it could be the one cancelled. */
let cancelling: Promise<unknown> = Promise.resolve();

export function createPasskeyRequest({ ask, save, cancel, discard, listen, show, done, back }: PasskeyDeps): PasskeyRequest {
  // Each start or stop takes a new turn: what belongs to an earlier one is ignored.
  let turn = 0;
  let draft: number | null = null;
  let saved = false;
  let view = OPENING;
  const set = (next: PasskeyView) => {
    view = next;
    show(next);
  };
  const drop = () => {
    if (draft !== null) void discard(draft).catch(() => undefined);
    draft = null;
  };
  /** The draft, or `null` if the screen went meanwhile. */
  async function request(current: () => boolean): Promise<number | null> {
    set(OPENING);
    await cancelling;
    if (!current()) return null;
    const unlisten = await listen((stage) => {
      if (current()) set(withStage(view, stage));
    });
    try {
      if (!current()) return null;
      return await ask();
    } finally {
      unlisten();
    }
  }
  return {
    async start() {
      const mine = ++turn;
      const current = () => mine === turn;
      try {
        const given = draft ?? (await request(current));
        if (given === null) return;
        if (!current()) {
          // The device answered when nobody was waiting any more.
          void discard(given).catch(() => undefined);
          return;
        }
        draft = given;
        set({ phase: 'saving' });
        await save(draft);
        draft = null;
        saved = true;
        if (current()) done();
      } catch (error) {
        if (!current()) return;
        const code = errorCode(error);
        const lost = code === 'notFound';
        const useless = draft !== null && !canSaveAgain(code);
        if (useless) drop();
        if (useless && !lost) back(error);
        else set({ phase: 'failed', error });
      }
    },
    stop() {
      turn++;
      drop();
      if (!saved) cancelling = cancel().catch(() => undefined);
    },
  };
}

/** What can be asked for a passkey now, while `asking`; `null` until the core answers. Asked again on coming back to the
 *  window: Bluetooth is turned on outside it. A failed first answer counts as «not here». */
export function usePasskeyAvailability(asking: boolean): PasskeyDevices | null {
  const [known, setKnown] = useState<PasskeyDevices | null>(null);
  useEffect(() => {
    if (!asking) return;
    let live = true;
    const check = () => {
      api.passkeyAvailable().then(
        (now) => live && setKnown(now),
        () => live && setKnown((before) => before ?? { phone: 'unsupported', key: false }),
      );
    };
    check();
    window.addEventListener('focus', check);
    return () => {
      live = false;
      window.removeEventListener('focus', check);
    };
  }, [asking]);
  return known;
}
