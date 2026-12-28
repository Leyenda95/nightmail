// Asking the core whether a new password is strong enough, while it is typed and before sending it.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { mock, test } from 'node:test';
import type { PasswordWeakness } from '../src/bindings/PasswordWeakness.ts';
import { CHECK_EVERY_MS, createPasswordCheck } from '../src/passwordCheck.ts';

/** A core whose answers are given by hand, in any order. */
function setup() {
  mock.timers.enable({ apis: ['setTimeout'] });
  const asked: { password: string; name?: string; ok: () => Promise<void>; fail: (code: string, reason?: PasswordWeakness) => Promise<void> }[] = [];
  const shown: (PasswordWeakness | null)[] = [];
  const settled = async () => {
    for (let i = 0; i < 5; i++) await Promise.resolve();
  };
  const check = createPasswordCheck(
    (password, name) =>
      new Promise<void>((resolve, reject) => {
        asked.push({
          password,
          name,
          ok: () => (resolve(), settled()),
          fail: (code, reason) => (reject({ code, reason }), settled()),
        });
      }),
    (weak) => shown.push(weak),
  );
  return { check, asked, shown };
}

const cases: [string, () => Promise<void>][] = [
  ['typing asks at most once per interval, about the last text, also without pausing', async () => {
    const { check, asked, shown } = setup();
    for (const text of ['c', 'ca', 'cab', 'caba']) {
      check.type(text);
      mock.timers.tick(CHECK_EVERY_MS / 4);
    }
    assert.deepEqual(asked.map((a) => a.password), ['caba']);
    await asked[0].fail('weakPassword', 'word');
    assert.deepEqual(shown, ['word']);
    // The next letters do not take the notice away: only the answer does.
    check.type('caballo verde lento');
    assert.deepEqual(shown, ['word']);
    mock.timers.tick(CHECK_EVERY_MS);
    await asked[1].ok();
    assert.deepEqual(shown, ['word', null]);
  }],
  ['an old answer is ignored', async () => {
    const { check, asked, shown } = setup();
    check.type('caballo');
    mock.timers.tick(CHECK_EVERY_MS);
    check.type('caballo verde lento');
    mock.timers.tick(CHECK_EVERY_MS);
    await asked[1].ok();
    await asked[0].fail('weakPassword');
    assert.deepEqual(shown, [null]);
  }],
  ['emptied: no notice at once and nothing asked', async () => {
    const { check, asked, shown } = setup();
    check.type('a');
    check.type('');
    mock.timers.tick(CHECK_EVERY_MS * 2);
    assert.deepEqual(asked, []);
    assert.deepEqual(shown, [null]);
  }],
  ['before sending: refused stays, accepted goes on, and a second press sends only once', async () => {
    const { check, asked, shown } = setup();
    const refused = check.accepts('aaaaaaaaaaaa');
    await asked[0].fail('weakPassword', 'repeats');
    assert.equal(await refused, false);
    assert.deepEqual(shown, ['repeats']);
    const first = check.accepts('caballo verde lento');
    const second = check.accepts('caballo verde lento');
    await asked[1].ok();
    await asked[2].ok();
    assert.deepEqual([await first, await second], [false, true]);
  }],
  ['the profile name goes with the password, and changing it asks again', async () => {
    const { check, asked, shown } = setup();
    check.type('zurriaga77', 'Trabajo');
    mock.timers.tick(CHECK_EVERY_MS);
    await asked[0].ok();
    check.type('zurriaga77', 'Zurriaga');
    mock.timers.tick(CHECK_EVERY_MS);
    await asked[1].fail('weakPassword', 'name');
    assert.deepEqual(asked.map((a) => a.name), ['Trabajo', 'Zurriaga']);
    assert.deepEqual(shown, [null, 'name']);
  }],
  ['a failure that is not about the password does not hold it back, and a closed screen sends nothing', async () => {
    const { check, asked, shown } = setup();
    const sent = check.accepts('caballo verde lento');
    await asked[0].fail('internal');
    assert.equal(await sent, true);
    assert.deepEqual(shown, [null]);
    const closed = check.accepts('caballo verde lento');
    check.stop();
    await asked[1].ok();
    assert.equal(await closed, false);
  }],
];

for (const [name, run] of cases) {
  test(name, async () => {
    try {
      await run();
    } finally {
      mock.timers.reset();
    }
  });
}

test('every new password asks the core and keeps the room of its notice', () => {
  for (const f of ['Welcome.tsx', 'PasswordChange.tsx']) {
    const src = readFileSync(new URL(`../src/screens/${f}`, import.meta.url), 'utf8');
    assert.match(src, /const \{ weak, accepts \} = usePasswordCheck\((one, name|fields\.next)\)/, f);
    assert.match(src, /weak \? weakText\(weak\) : null/, f);
    assert.match(src, /errorRoom=\{weakTexts\(\)\}/, f);
  }
});
