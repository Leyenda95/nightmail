# Contracts

This folder holds the two Compact contracts NightMail runs on Midnight. `src/NightMailRegistry.compact` is the registry of plans and addresses: it stores the issued plans, the slots already spent and, for each address, its public signing key (`authPk`) and the hash of its public encryption key (`encPk`: 32 bytes the contract does not look at), and its header explains what is public and what stays private. `src/TestToken.compact` is the test NightMail token with a faucet, for test networks only. The contracts never see mail. Nothing here runs on its own: `npm run compile -w contracts` writes the compiled contracts and ZK keys to `managed/`, which `packages/midnight` and the helper process (`apps/midnight-sidecar`) import, and the server deploys them with `deploy-contracts`. `npm run vectors -w contracts` regenerates `packages/test-vectors/contract/registry.json`. You need the Compact compiler 0.36.1; for setup, see the [root README](../README.md).

**Run its tests** (from the repository root): `npm test -w contracts`. It compiles a simulator build (`managed/*-sim`, no ZK keys) and runs the tests against it, with no network needed.

`src/SendStamp.compact` is a third contract that is never deployed on any network: the circuit of the anonymous send stamp, which apps prove and the mail server verifies off chain against one fixed local deployment (`packages/midnight/stamp/deploy.json`). A stamp shows that its sender holds a bono of the registry that has not expired, that it has sends left today (50 with the free plan, 500 with the paid one), and that it was made for one envelope and one mail server. `test/stamp.test.ts` tries to cheat the circuit in every way its asserts forbid, and pins the compiled circuit by the hash of its ZKIR. What to update when it changes is listed in `apps/server/README.md`.

**Bonos expire by period.** A leaf of the registry's `bonos` tree is good until the period after the one it was issued in (`bonoPeriods`); the operator starts the next period with `advancePeriod`. A bono is renewed with a new leaf of the same secret, which gives no extra addresses nor sends.

**Mutation tests**: `npm run test:mutants -w contracts` changes the contracts one line at a time (`scripts/mutants/*.json`) and checks that some test fails each time; `npm run test:mutants -w contracts -- stamp` does it for one contract. It rewrites `managed/*-sim` while it runs, so run nothing else that uses the simulator builds meanwhile.

## Maintenance: who can change a deployed contract, and how

A Midnight contract carries a **maintenance authority**: a committee of signature keys and a threshold. A maintenance update signed by that many of them can insert or remove the verifier key of any circuit, which means adding, replacing or disabling a circuit, and can replace the authority itself. It cannot touch the state directly, but a circuit it adds can: one that rewrote the keys of an address would hand that address's future mail to someone else. So this authority is the most dangerous key of the service.

What the ledger enforces, checked against the real ledger in `apps/server/test/maintenance.test.ts`: the signatures and the threshold; a counter that every update must name and that grows by one with each update (no replay); and that a circuit's key is removed before another is inserted. What it does **not** enforce is any delay: an update with enough signatures applies at once. The notice period below is therefore kept by people and by the app, not by the chain.

**The rules.**

1. **Keys off the server.** `deploy-contracts` deploys with a single key it writes to the operator folder (`maintenance-key-registry`), because a deployment takes one key. On a public network that key is used once, to hand the authority to the committee, and is then deleted. Committee keys are made with `maintenance keygen` on machines that are not the server (for mainnet: three people or three offline devices, threshold 2) and never leave them: only signature files travel.
2. **Announce, wait, sign.** A change starts as a proposal file (`maintenance propose-upgrade` or `propose-authority`): plain JSON with the contract, each step, the reason and the earliest time it may be signed. It is published where users can see it (the repository and the release notes) and, when the deployment's counter is pinned in the app (below), an app release that knows the change goes out during the wait. Each signer runs `maintenance show` on their own machine, which recomputes the proposal and tells whether every inserted key is the one **their own** compiled contracts give, and then `maintenance sign`. `sign` refuses before the announced time and before that machine has known the proposal for the network's notice period (7 days on any network that is not a test network; none on `undeployed` and `preprod`), whatever dates the file claims: one compromised machine, the server included, cannot skip the wait.
3. **Anyone can send it.** `maintenance submit <proposal> <signatures...>` checks the signatures, the threshold and that the contract is still at the counter the proposal was written for; with `--apply` the operator wallet pays the fee (stop the payer first, as for a deployment) and the result is read back from the chain. A signature covers the update, not the transaction, so it does not expire while the others are collected.
4. **Everyone watches.** `packages/midnight/src/registry-circuits.json` lists every circuit of the registry and the hash of every verifier key it has had, and, for the public deployments, the maintenance counters that are expected. The app compares the deployed contract with that list every time it reads it and refuses to read addresses from it, prove against it or pay to it if there is a circuit or a key it does not know, or a counter nobody announced (the user is told that the service changed without notice). The counter also gives away a circuit that was added, used and removed again. The mail server logs every maintenance update and every such difference (`registry: MAINTENANCE UPDATE of the contract`, `registry: THE CONTRACT IS NOT THE KNOWN ONE`), and the preprod watch turns them into alerts. `npm run maintenance -w apps/server -- status` shows the same comparison at any time.

**Commands** (`npm run maintenance -w apps/server -- <command>`; details in the header of `apps/server/src/bin/maintenance.ts`):

| Where | Command | What it does |
|---|---|---|
| Operator's machine | `status` | Circuits and authority on chain next to the compiled ones, and whether apps accept the contract |
| Operator's machine | `propose-upgrade --out p.json --reason "..."` | Proposal that makes the deployed circuits the compiled ones (only what differs) |
| Operator's machine | `propose-authority --committee k1,k2,k3 --threshold 2 --out p.json --reason "..."` | Proposal that hands the authority to a committee (`--renounce` gives it up for good) |
| Each signer's machine (no network) | `keygen <file>`, `pubkey <file>` | A new signing key (0600) and its verifying key |
| Each signer's machine (no network) | `show p.json [--key <file>]`, `sign p.json --key <file> --out s.json` | Check a proposal against the local compiled contracts; sign it once its time has come |
| Operator's machine | `submit p.json s1.json s2.json [--apply]` | Check everything; with `--apply`, send it |

A signer's machine needs this repository at the announced commit with `npm ci --ignore-scripts` and the contracts compiled (`npm run compile -w contracts`): compiling there is what makes `show` an independent check.

**When a change is prepared**, in this order: change the contract and compile; `npm run circuits -w packages/midnight` (puts the new keys first in `registry-circuits.json` and keeps the earlier ones); add the next counter to that deployment's `counters` in the same file; write the proposal and publish it; release the app and the server image; collect the signatures after the wait; `submit --apply`; `status`. Once no supported app is older than the change, the earlier keys and counters can be removed from the file.

### The update pending on preprod (bonos that expire)

The registry on preprod (`e542c238…d2d1`) was deployed before bonos expired: its `issueBono` and `buyBono` are the earlier ones and it has no `advancePeriod`. Its state has the same shape (the `period` field was reserved from the start), so it does not need to be deployed again. With the contracts of this commit compiled (`npm run compile -w contracts`, fingerprint `aaf809d4…2912`), on the machine that holds the operator folder:

```bash
export NIGHTMAIL_NETWORK=preprod
npm run maintenance -w apps/server -- status          # advancePeriod MISSING, issueBono and buyBono ANOTHER KEY, counter 0
npm run maintenance -w apps/server -- propose-upgrade --out upgrade.json --reason "bonos that expire by period"
npm run maintenance -w apps/server -- show upgrade.json --key .data/operator/preprod/maintenance-key-registry
npm run maintenance -w apps/server -- sign upgrade.json --key .data/operator/preprod/maintenance-key-registry --out upgrade.sig.json
# stop the payer, then:
npm run maintenance -w apps/server -- submit upgrade.json upgrade.sig.json          # checks only
npm run maintenance -w apps/server -- submit upgrade.json upgrade.sig.json --apply  # sends it
npm run maintenance -w apps/server -- status          # everything "as compiled", counter 1; exit code 0
```

The proposal must have exactly five steps: insert `advancePeriod`, remove and insert `buyBono`, remove and insert `issueBono`. `registry-circuits.json` already lists both versions of those two keys and counters 0 and 1 for that address, so the app of this commit accepts the contract before and after. Leaves issued before the update have no expiry and stay good; bonos issued after it expire by period. This exact update is rehearsed on a local ledger with the keys of the deployed contract in `apps/server/test/maintenance.test.ts` ("the pending upgrade"); it has not been run against a node, so try it first on the local network (`tools/dev/up.sh`), where `status` must end the same way. The alternative is a fresh deployment (`deploy-contracts` with an empty operator folder), which loses the test addresses and bonos and needs the new addresses written into the app (`apps/desktop/src-tauri/src/network.rs`) and into `registry-circuits.json`.

### Moving to a new contract

A maintenance update covers changes that keep the state: new or corrected circuits over the same fifteen fields. Anything that changes the fields, a struct, the tree depth or a sealed value (`paymentColor`) needs a **new contract at a new address**, and the address is part of every hash (`ctx`), so nothing carries over by itself: bonos, slots and addresses of the old contract mean nothing to the new one. The plan, to be detailed when it is first needed:

1. **Design for it now.** The new contract takes the old one's final state as a commitment at deployment (the root of its `bonos` tree and a Merkle root over its `addresses`), and has circuits to claim against them: `migrateAddress` (the holder proves knowledge of the slot secret behind an old record and re-registers the same name or alias with its keys) and `migrateBono` (a leaf of the old tree becomes a leaf of the new one, once). Names stay reserved for their old holders until a deadline.
2. **Freeze the old contract** with a maintenance update that removes its writing circuits (`registerMailbox`, `createAlias`, `issueBono`, `buyBono`) at an announced block, so its final state is fixed and public before the new one commits to it. Reading continues.
3. **Announce and release**, with the same notice as any maintenance: the proposal for the freeze, the new contract's source and address, and an app that knows both (two entries in `network.rs` and in `registry-circuits.json`). The app migrates each address by itself the first time it opens, and until an address has migrated the server keeps resolving it from the old registry.
4. **Dual-run window** (months, not days): the server indexes both registries; mail to an address that has not migrated is sealed to its old keys. At the deadline, names that were not claimed are released and the old index is dropped.
5. **Never** migrate by copying records with an operator-only circuit: that circuit would be exactly the "rewrite any address" power this section exists to prevent. Every record must be re-proved by its holder.

Until that design exists and is audited, the field list of `NightMailRegistry` is treated as final (its header says so, and a test pins the state paths).
