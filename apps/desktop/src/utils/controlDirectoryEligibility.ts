type DirectoryCapabilities = {
  online: boolean;
  host_online?: boolean;
  allow_control?: boolean;
};

/** Presence and control permission are separate claims. Unknown remote partner IDs
 * still go through the existing authenticated connection path. */
export function controlDirectoryBlockReason(
  device: DirectoryCapabilities | undefined,
  mobile: boolean,
): "control-disabled" | "host-not-ready" | null {
  if (!device) return null;
  if (device.allow_control === false) return "control-disabled";
  if (device.host_online === false || (!device.online && device.host_online !== true) ||
      (mobile && device.host_online === undefined)) return "host-not-ready";
  return null;
}
