package io.qlink.viewer

/**
 * Hub presence alone cannot establish desktop capability: mobile file hosts
 * also register as online/live. Deliberately keep the file/terminal routes
 * independent, and never use these UI checks as native authorization.
 */
internal enum class DesktopEntryBlock { SELF, FILE_ONLY, DISABLED, UNKNOWN, NOT_LIVE }
internal fun desktopEntryBlock(
    device: AccountDevice?,
    target: String,
    self: String,
    recovery: Boolean = false,
    unknownAssist: Boolean = false,
): DesktopEntryBlock? {
    if (target.isBlank() || target == self || (device != null && device.deviceId == self)) return DesktopEntryBlock.SELF
    if (device == null) return if (unknownAssist || recovery) null else DesktopEntryBlock.UNKNOWN
    val os = device.osName.trim().lowercase(java.util.Locale.ROOT)
    // Current Android/iOS clients provide file hosting, not desktop capture.
    if (listOf("android", "ios", "ipados", "iphone", "ipad").any(os::contains))
        return DesktopEntryBlock.FILE_ONLY
    if (!device.allowControl) return DesktopEntryBlock.DISABLED
    val desktop = os == "win" || os == "mac" || listOf("windows", "win32", "win64", "macos", "mac os", "darwin", "linux").any(os::contains)
    if (!desktop) return DesktopEntryBlock.UNKNOWN
    if ((!device.online || !device.hostOnline) && !recovery) return DesktopEntryBlock.NOT_LIVE
    return null
}
