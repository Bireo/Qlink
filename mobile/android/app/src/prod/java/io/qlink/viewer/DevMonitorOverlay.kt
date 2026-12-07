package io.qlink.viewer

import androidx.compose.runtime.Composable

@Composable
fun DevMonitorOverlay(
    hubHttp: String,
    token: String,
    deviceId: String,
    nativeClient: QlinkNative,
    onToast: (String) -> Unit,
) {
    // Formal prod build: Dev Monitor & AutoTest suite are completely excluded at compile time.
}
