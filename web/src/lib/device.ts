import { Skin } from "../gen/opendeskphone/v1/model_pb";
import { Capability, SystemPhase, type SystemInfo } from "../gen/opendeskphone/v1/status_pb";

/// What the interface shows of a device.  `analog`: the device has FXS
/// lines, each with the account of its index.  `screen`: the device has a
/// display and line keys.  `recovery`: the system is in its recovery phase;
/// `recoveryImage`: in a recovery image, which has no accounts, lines, or
/// provisioning.
export type Device = {
  analog: boolean;
  screen: boolean;
  recovery: boolean;
  recoveryImage: boolean;
  bluetooth: boolean;
  can: (c: Capability) => boolean;
};

export function device(sys: SystemInfo | undefined): Device {
  return {
    analog: (sys?.fxsLines ?? 0) > 0,
    screen: (sys?.skin ?? Skin.UNSPECIFIED) !== Skin.UNSPECIFIED,
    recovery: sys?.phase === SystemPhase.RECOVERY,
    recoveryImage: !!sys?.recoveryImage,
    bluetooth: !!sys?.hasBluetooth,
    can: (c) => !!sys?.capabilities.includes(c),
  };
}
