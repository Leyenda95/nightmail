//! Network deadlines of the core on the paths that go through Tor, in one place.
//!
//! PROVISIONAL: sized from the measures we have; the
//! final values come from a real preprod-over-Tor measurement (the sidecar's own deadlines live in
//! `apps/midnight-sidecar/src/deadlines.ts`).
//!
//! Servers on this machine (the local test network) are always reached directly: there a deadline only matters when
//! a service hangs, so the longer values cost nothing while everything answers.
//!
//! Why the connect deadline through Tor is long: it covers the whole SOCKS exchange with the bridge, and the bridge
//! only answers once arti has the stream, which for an onion service includes fetching its descriptor, the
//! rendezvous and introduction circuits and, when the service is under attack, solving its proof of work (about 3 ms
//! per unit of effort on the development PC: effort 10000, arti's maximum, takes 25 s on average and up to 87 s was
//! seen). A short connect deadline would cut exactly the clients that must get through while the server defends
//! itself.

use std::time::Duration;

/// Longest a request waits for Tor to be ready before failing with nothing sent. The same as the bridge's hold
/// ([`crate::tor::BRIDGE_WAIT`]), so the core and the sidecar give up on a Tor that does not come at the same time.
pub const TOR_WAIT: Duration = Duration::from_secs(60);
/// Through Tor, until the connection is open: the bridge, the circuit, the onion service (with its proof of work under
/// attack) and TLS. Was 60 s; the plan's 15 s would cut a proof of work from effort ~5000 up.
pub const TOR_CONNECT: Duration = Duration::from_secs(120);
/// Through Tor, the whole request: the wait for Tor, the connection and the answer with its body. Was 150 s. Leaves
/// 20 s for the answer after the longest wait for Tor and the longest connection. The server gives up at 120 s on its
/// side.
pub const TOR_TOTAL: Duration = Duration::from_secs(200);
/// Direct connections (this machine, or without Tor by the user's choice): unchanged.
pub const DIRECT_CONNECT: Duration = Duration::from_secs(15);
pub const DIRECT_TOTAL: Duration = Duration::from_secs(150);

/// Through Tor, the shortest wait for a check of whether a server answers: a first contact with an onion service takes
/// up to ~20 s. Under attack a check may still say "no": the bridge finishes the connection anyway, so the next check
/// (30 s later, same circuit) finds it ready.
pub const TOR_ANSWER_WAIT: Duration = Duration::from_secs(30);
/// Each NightMail server check from the status panel, directly (through Tor at least [`TOR_ANSWER_WAIT`]).
pub const SERVER_PING_WAIT: Duration = Duration::from_secs(5);
/// Whether the relayer answers before a payment, directly (through Tor at least [`TOR_ANSWER_WAIT`]).
pub const REACH_WAIT: Duration = Duration::from_secs(5);
/// The mail server's time when a profile is restored, on a circuit of its own; the local clock if it does not answer
/// in time. Was 20 s, the edge of what a first onion contact takes; now as long as a server check.
pub const RESTORE_TIME_WAIT: Duration = Duration::from_secs(30);

/// One mail sync round (one mailbox): two whole requests at the Tor limit, so one slow request does not cut every turn.
pub const SYNC_ROUND: Duration = Duration::from_secs(2 * 200);

/// The sidecar's `ping` (status panel). Above the sidecar's own deadline for the indexer through Tor (15 s), so its
/// answer, not this, says what is down.
pub const SIDECAR_PING: Duration = Duration::from_secs(20);
/// The sidecar's `chain.head` (the node's latest block). Above the sidecar's own 15 s; a failure falls back to the
/// indexer, so it is not waited for longer.
pub const SIDECAR_HEAD: Duration = Duration::from_secs(20);
/// Short sidecar calls (`contract.hashes`, `contract.snapshot`, `wallet.releasePurchase`). The first page of
/// `contract.snapshot` asks the indexer twice in a row (latest height, then the state at it), each up to the sidecar's
/// own indexer deadline (90 s: its 60 s to connect through Tor and the answer): above twice that.
pub const SIDECAR_SHORT: Duration = Duration::from_secs(200);
/// `contract.findBonos`: also two indexer requests in a row (latest height, then the state), and the search. Above
/// twice the sidecar's indexer deadline. (`contract.proveCall` makes the same two plus the local prover, 5 min, well
/// inside its 10 min; the wallet calls have deadlines of tens of minutes.)
pub const SIDECAR_FIND: Duration = Duration::from_secs(240);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_high_proof_of_work_fits_in_the_connect_deadline_through_tor() {
        // arti's maximum effort (10000) took up to 87 s on the development PC, plus the circuits.
        assert!(TOR_CONNECT >= Duration::from_secs(90));
        assert!(TOR_CONNECT > DIRECT_CONNECT);
    }

    #[test]
    fn a_request_through_tor_has_room_to_wait_for_tor_and_then_connect() {
        assert!(TOR_TOTAL > TOR_WAIT + TOR_CONNECT, "and then some room for the answer");
        assert!(TOR_TOTAL > Duration::from_secs(120), "longer than the server's own limit");
    }

    #[test]
    fn the_core_and_the_bridge_give_up_on_tor_together() {
        assert_eq!(TOR_WAIT, crate::tor::BRIDGE_WAIT);
    }

    #[test]
    fn a_sync_round_holds_two_whole_requests_through_tor() {
        assert!(SYNC_ROUND >= 2 * TOR_TOTAL);
    }

    #[test]
    fn checks_through_tor_wait_at_least_for_a_first_onion_contact() {
        assert!(TOR_ANSWER_WAIT >= Duration::from_secs(20));
        assert!(RESTORE_TIME_WAIT >= TOR_ANSWER_WAIT);
    }

    /// A deadline of the sidecar, read from its source: `export const NAME = 15_000;`.
    fn sidecar_ms(name: &str) -> Duration {
        let source = include_str!("../../../midnight-sidecar/src/deadlines.ts");
        let line = source.lines().find(|l| l.starts_with(&format!("export const {name} = "))).expect(name);
        let value = line.split('=').nth(1).unwrap().trim().trim_end_matches(';').replace('_', "");
        Duration::from_millis(value.parse().expect(name))
    }

    #[test]
    fn the_core_waits_longer_than_the_sidecar_does_for_its_servers() {
        assert!(SIDECAR_PING > sidecar_ms("PING_INDEXER_TIMEOUT_MS"));
        assert!(SIDECAR_PING > sidecar_ms("PING_PROVER_TIMEOUT_MS"));
        assert!(SIDECAR_HEAD > sidecar_ms("HEAD_TIMEOUT_MS"));
        // contract.snapshot (first page) and contract.findBonos ask the indexer twice in a row.
        assert!(SIDECAR_SHORT > 2 * sidecar_ms("INDEXER_TIMEOUT_MS"));
        assert!(SIDECAR_FIND > 2 * sidecar_ms("INDEXER_TIMEOUT_MS"));
        assert_eq!(sidecar_ms("CONNECT_TIMEOUT_MS"), TOR_WAIT, "the sidecar gives up with the bridge's hold");
    }
}
