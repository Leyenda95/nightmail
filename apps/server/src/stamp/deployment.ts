// The one SendStamp deployment the send stamps are checked against, pinned in the server's code:
// packages/midnight/stamp/deploy.json, the same file the app proves with. The verifier binary carries the same two
// values and says them when it is ready; a verifier built for another deployment (another circuit, another verifier
// key) is not used. They change only with contracts/src/SendStamp.compact:
//   node apps/midnight-sidecar/scripts/stamp-deploy.ts          writes deploy.json again
//   node apps/midnight-sidecar/scripts/stamp-deploy.ts --check  checks it against the compiled contract
// and then these constants, the ones in apps/server/stamp-verifier/src/lib.rs and its test stamps are updated.

/** The fixed deployment's address. */
export const STAMP_ADDRESS = 'd474cf11f638bb0e6751e4bd0560772d33234b640a5de3b2049ca68bd5563049';
/** SHA-256 of the deployment's serialized ledger state, which holds the verifier key of `sendStamp`. */
export const STAMP_STATE_SHA256 = '43247e0a718bfb67d3660d57603852079bd1fe949eb2ec1675e62654937f0d42';
