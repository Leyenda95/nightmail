// How long a mail usually waits for its turn before it goes out, for the "i" of the notice after «Enviar»
// (`screens/Main.tsx`, `compose.waitsTurnWhen`). The only place to change it.
//
// Where it comes from: a mail to a public mailbox goes at the next write moment of the cover traffic
// (src-tauri `mail/send/paced.rs`, `mail/cover.rs`): gaps with no memory, 20 seconds on average (`write_mean`), 1 to
// 100 seconds. For one recipient with nothing ahead, about 20 s, and 2 minutes cover nearly every case. More
// recipients, or other writes waiting before it, take one moment each (ten recipients, some three minutes).

/** Minutes within which a mail usually goes out (an honest, rounded upper figure, not an average). */
export const SEND_WAIT_MINUTES = 2;
