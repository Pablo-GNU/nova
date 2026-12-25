#include "esp_wifi_types.h"

/* Keep these synchronized with the integer mappings in ui/wifi_portable.c. */
_Static_assert(WIFI_AUTH_OPEN == 0, "auth enum changed");
_Static_assert(WIFI_AUTH_WPA2_PSK == 3, "auth enum changed");
_Static_assert(WIFI_AUTH_WPA_WPA2_PSK == 4, "auth enum changed");
_Static_assert(WIFI_AUTH_WPA3_PSK == 6, "auth enum changed");
_Static_assert(WIFI_AUTH_WPA2_WPA3_PSK == 7, "auth enum changed");
_Static_assert(WIFI_AUTH_WPA3_EXT_PSK == 11, "auth enum changed");
_Static_assert(WIFI_AUTH_WPA3_EXT_PSK_MIXED_MODE == 12, "auth enum changed");
_Static_assert(WIFI_REASON_AUTH_EXPIRE == 2, "reason enum changed");
_Static_assert(WIFI_REASON_ASSOC_LEAVE == 8, "reason enum changed");
_Static_assert(WIFI_REASON_MIC_FAILURE == 14, "reason enum changed");
_Static_assert(WIFI_REASON_4WAY_HANDSHAKE_TIMEOUT == 15, "reason enum changed");
_Static_assert(WIFI_REASON_GROUP_KEY_UPDATE_TIMEOUT == 16, "reason enum changed");
_Static_assert(WIFI_REASON_802_1X_AUTH_FAILED == 23, "reason enum changed");
_Static_assert(WIFI_REASON_NO_AP_FOUND == 201, "reason enum changed");
_Static_assert(WIFI_REASON_AUTH_FAIL == 202, "reason enum changed");
_Static_assert(WIFI_REASON_HANDSHAKE_TIMEOUT == 204, "reason enum changed");
_Static_assert(WIFI_REASON_NO_AP_FOUND_W_COMPATIBLE_SECURITY == 210, "reason enum changed");
_Static_assert(WIFI_REASON_NO_AP_FOUND_IN_AUTHMODE_THRESHOLD == 211, "reason enum changed");
_Static_assert(WIFI_REASON_NO_AP_FOUND_IN_RSSI_THRESHOLD == 212, "reason enum changed");
