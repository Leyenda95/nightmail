// How a profile is opened on any device: chosen when creating and when restoring (`MethodStep`, Welcome.tsx), and with a
// passkey, where it is kept (`DeviceStep`). Their texts are in `onboarding.welcome.method.methods` and
// `onboarding.welcome.device.devices`. Pure, so it can be tested with `node --test`.
import type { PasskeyDevice } from './bindings/PasskeyDevice.ts';
import type { PasskeyDevices } from './bindings/PasskeyDevices.ts';

/** In the order they are offered. */
export const ACCESS_METHODS = ['phrase', 'passkey'] as const;
export type AccessMethod = (typeof ACCESS_METHODS)[number];
const PASSKEY_DEVICES = ['phone', 'key'] as const satisfies readonly PasskeyDevice[];

/** Where a passkey can be kept. What this system can never use is not even shown. */
export function passkeyDevices({ phone, key }: PasskeyDevices): PasskeyDevice[] {
  return PASSKEY_DEVICES.filter((device) => (device === 'phone' ? phone !== 'unsupported' : key));
}

/** The methods to offer. */
export function accessMethods(devices: PasskeyDevices): AccessMethod[] {
  return ACCESS_METHODS.filter((method) => method !== 'passkey' || passkeyDevices(devices).length > 0);
}

/** Why the phone is shown but cannot be chosen now. */
export function phoneOff({ phone }: PasskeyDevices): 'bluetoothOff' | 'noBluetooth' | null {
  return phone === 'bluetoothOff' || phone === 'noBluetooth' ? phone : null;
}

/** Why a passkey cannot be chosen now: the reason of the phone, unless a security key can be used. */
export function passkeyOff(devices: PasskeyDevices): 'bluetoothOff' | 'noBluetooth' | null {
  return devices.key ? null : phoneOff(devices);
}

/** The option when there is nothing to choose, so its step is skipped. `null`: the user has to choose. */
export function onlyOption<T>(options: readonly T[]): T | null {
  return options.length === 1 ? options[0] : null;
}
