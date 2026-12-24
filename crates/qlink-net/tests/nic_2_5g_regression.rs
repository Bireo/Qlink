use qlink_net::nic::is_wireless_or_cellular_interface_name;

#[test]
fn regression_2_5g_wired_ethernet_is_not_misclassified_as_5g_cellular() {
    // 2.5G / 2.5GbE wired Ethernet adapters must never be classified as 5G cellular.
    for wired in [
        "Realtek Gaming 2.5GbE Family Controller",
        "Realtek Gaming 2.5G Ethernet",
        "Intel(R) Ethernet Controller I225-V 2.5G",
        "USB-C 2.5G LAN",
    ] {
        assert!(
            !is_wireless_or_cellular_interface_name(wired),
            "wired NIC {wired:?} must not be classified as wireless/cellular (5G)"
        );
    }

    // Genuine 5G / 4G / LTE cellular adapters must still be detected.
    for cellular in [
        "Qualcomm Snapdragon X65 5G Modem",
        "WWAN 5G",
        "Fibocom L860-GL 4G LTE",
    ] {
        assert!(
            is_wireless_or_cellular_interface_name(cellular),
            "cellular NIC {cellular:?} must be classified as wireless/cellular"
        );
    }
}
