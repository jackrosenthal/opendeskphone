//! Every user-visible string of the native UI, in one table.  English only
//! for now; a translation layer would replace this module.

pub const PRODUCT: &str = "Open Desk Phone";

// Softkeys and actions.
pub const MORE: &str = "More...";
pub const DELETE: &str = "Delete";
pub const BACK: &str = "Back";
pub const CANCEL: &str = "Cancel";
/// The action key of the on-screen keyboard: the text is done, or there
/// is another field to go on to.
pub const DONE: &str = "Done";
pub const NEXT: &str = "Next";
pub const CONNECT: &str = "Connect";
pub const OK: &str = "OK";
pub const SELECT: &str = "Select";
/// Show or hide what a masked field holds.
pub const SHOW: &str = "Show";
pub const HIDE: &str = "Hide";
/// Under a multi-tap field while no key is pending.
pub const TYPING_HINT: &str = "Press 2 twice for b, * for symbols";
pub const SAVE: &str = "Save";
pub const EDIT: &str = "Edit";
pub const YES: &str = "Yes";
pub const NO: &str = "No";
pub const EXIT: &str = "Exit";
pub const DIAL: &str = "Dial";
pub const ANSWER: &str = "Answer";
pub const IGNORE: &str = "Ignore";
pub const REJECT: &str = "Reject";
pub const VOICEMAIL: &str = "VM";
pub const END_CALL: &str = "End Call";
pub const HOLD: &str = "Hold";
pub const RESUME: &str = "Resume";
pub const TRANSFER: &str = "Transfer";
pub const CONFERENCE: &str = "Conference";
pub const SPLIT: &str = "Split";
pub const PARK: &str = "Park";
pub const NEW_CALL: &str = "New Call";
pub const CONSULT: &str = "Consult";
pub const BLIND: &str = "Blind";
pub const COMPLETE: &str = "Complete";
pub const JOIN: &str = "Join";
pub const SWAP: &str = "Swap";
pub const MENU: &str = "Menu";
pub const APPS: &str = "Apps";
pub const LOG: &str = "Log";
pub const CONTACTS: &str = "Contacts";
pub const DND: &str = "DND";
pub const DND_OFF: &str = "DND Off";
pub const MISSED_CALLS_KEY: &str = "Missed Calls";
pub const FORWARD: &str = "Forward";
pub const REDIAL: &str = "Redial";
pub const CLEAR: &str = "Clear";
pub const DETAILS: &str = "Details";
pub const RETRY: &str = "Retry";
pub const SKIP: &str = "Skip";
pub const MANUAL: &str = "Manual";
pub const REBOOT: &str = "Reboot";
pub const PLAY: &str = "Play";
pub const PAGE: &str = "Page";
pub const ON: &str = "On";
pub const OFF: &str = "Off";
pub const TOGGLE: &str = "Toggle";
pub const DISMISS: &str = "Dismiss";
pub const SNOOZE: &str = "Snooze";
pub const ALARM: &str = "Alarm";
pub const ROLLBACK: &str = "Roll back";
/// Touch: followed by the number called ("Call 1003").
pub const CALL: &str = "Call";
pub const RESTART: &str = "Restart";
/// Touch: the button of the choices a first-time user rarely needs.
pub const MORE_CHOICES: &str = "More";
pub const TRY_AGAIN: &str = "Try again";
pub const NEVER: &str = "Never";
/// Units after a number ("15 s", "10 min").
pub const SECONDS_SHORT: &str = "s";
pub const MINUTES_SHORT: &str = "min";
/// Touch: the menus' names for what "Status" is on the other models
/// ("Status" is the presence's).
pub const PHONE_STATUS: &str = "Phone status";
pub const NETWORK_STATUS: &str = "Network status";
pub const NETWORK_SETTINGS: &str = "Network settings";
pub const ABOUT_PHONE: &str = "About this phone";
/// Short forms for softkey labels too wide for their keys.  A label found
/// here whole takes its short form; otherwise each of its words found here
/// takes its short form, e.g., "Call Transfer" becomes "Call Xfer".
pub const SOFTKEY_SHORT: &[(&str, &str)] = &[
    (CALL_LOG, LOG),
    (MISSED_CALLS_KEY, "Missed"),
    (END_CALL, "End"),
    (NEW_CALL, "New"),
    (BLUETOOTH, "BT"),
    ("Calendar", "Cal"),
    (CONFERENCE, "Conf"),
    (CONNECT, "Conn"),
    (CONTACTS, "Conts"),
    ("Diagnostics", "Diag"),
    ("Directory", "Dir"),
    (BT_DISCONNECT, "Discon"),
    ("Extension", "Ext"),
    (FORWARD, "Fwd"),
    ("Message", "Msg"),
    ("Messages", "Msgs"),
    (NETWORK, "Net"),
    (TRANSFER, "Xfer"),
    (VOICEMAIL_TITLE, VOICEMAIL),
];

// Boot, recovery, provisioning.
pub const STARTING: &str = "Starting\u{2026}";
pub const STARTING_CONFIG: &str = "Reading the configuration\u{2026}";
pub const STARTING_AUDIO: &str = "Starting audio\u{2026}";
pub const STARTING_TELEPHONY: &str = "Starting telephony\u{2026}";
pub const STARTING_APPS: &str = "Starting apps\u{2026}";
pub const STARTING_WEB: &str = "Starting the web interface\u{2026}";
pub const WAITING_NETWORK: &str = "Waiting for network\u{2026}";
pub const NO_LINK: &str = "Network cable unplugged";
pub const GETTING_ADDRESS: &str = "Getting an address\u{2026}";
pub const NETWORK_FAILED: &str = "Network setup failed";
pub const SHUTTING_DOWN: &str = "Restarting\u{2026}";
pub const RECOVERY_TITLE: &str = "Recovery";
pub const RECOVERY_TEXT: &str = "The settings storage could not be mounted. Nothing was erased. Use the web page to repair or reset it.";
pub const PROV_TITLE: &str = "Setup";
pub const PROV_DISCOVERING: &str = "Looking for a server\u{2026}";
pub const PROV_SELECT_SERVER: &str = "Select a server";
pub const PROV_ENTER_SERVER: &str = "Server address";
pub const PROV_CONTACTING: &str = "Contacting server\u{2026}";
pub const PROV_SELECT_USER: &str = "Select your extension";
pub const PROV_ENTER_PIN: &str = "Enter PIN";
pub const PROV_FETCHING: &str = "Fetching configuration\u{2026}";
pub const PROV_APPLYING: &str = "Applying configuration\u{2026}";
pub const PROV_FAILED: &str = "Setup failed";
pub const PROV_ENTER_MANUALLY: &str = "Enter address\u{2026}";
pub const PROV_NO_SERVER: &str = "Use without a server";
/// Touch: the lines under the lists' titles, and the users' filter.
pub const PROV_SELECT_SERVER_HINT: &str = "Choose your phone system, or enter its address.";
pub const PROV_SELECT_USER_HINT: &str = "Choose the extension this phone is for.";
pub const PROV_FILTER: &str = "Find a name or extension";
pub const PROV_NO_MATCH: &str = "No extension matches";
pub const PROV_NO_MATCH_HINT: &str = "Check the spelling, or change the search above.";
pub const PROV_OTHER_ADDRESS: &str = "Enter a different address";
/// Touch: before the server's error code, under a failure.
pub const PROV_ERROR: &str = "error";

// Idle.
pub const NO_ACCOUNTS: &str = "No accounts configured";
pub const NOT_REGISTERED: &str = "Not registered";
pub const REGISTERING: &str = "Registering\u{2026}";
pub const DND_ON: &str = "Do Not Disturb";
pub const FORWARD_ON: &str = "Forwarding to";
pub const MISSED_CALLS: &str = "missed";
pub const NEW_MESSAGES: &str = "new";
pub const UNUSED: &str = "";

// Dialer and calls.
pub const NEW_CALL_TITLE: &str = "New Call";
pub const TRANSFER_TO: &str = "Transfer to";
pub const CONFERENCE_WITH: &str = "Conference with";
pub const INCOMING_CALL: &str = "Incoming";
pub const CALLING: &str = "Calling";
pub const RINGING: &str = "Ringing\u{2026}";
pub const CONNECTED: &str = "Connected";
pub const ON_HOLD: &str = "On hold";
pub const HELD_BY_REMOTE: &str = "Held by other party";
pub const TRANSFERRING: &str = "Transferring\u{2026}";
pub const IN_CONFERENCE: &str = "Conference";
pub const CALL_ENDED: &str = "Call ended";
pub const CALL_FAILED: &str = "Call failed";
pub const BUSY: &str = "Busy";
pub const NO_ANSWER: &str = "No answer";
pub const REJECTED: &str = "Declined";
pub const MUTED: &str = "Muted";
pub const UNKNOWN_CALLER: &str = "Unknown";
pub const PAGING: &str = "Paging";
pub const SECURE: &str = "Secure";

// Call log.
pub const CALL_LOG: &str = "Call Log";
pub const ALL: &str = "All";
pub const MISSED: &str = "Missed";
pub const RECEIVED: &str = "Received";
pub const PLACED: &str = "Placed";
pub const NO_CALLS: &str = "No calls";
pub const CLEAR_LOG_Q: &str = "Clear the call log?";
pub const DURATION: &str = "Duration";
/// Touch: the call log's empty tabs, its button, and its question.
pub const NO_MISSED_CALLS: &str = "No missed calls";
pub const NO_RECEIVED_CALLS: &str = "No received calls";
pub const NO_PLACED_CALLS: &str = "No placed calls";
pub const NO_CALLS_HINT: &str = "Calls made, answered, and missed on this phone are listed here.";
pub const CLEAR_LOG: &str = "Clear call log";
pub const CLEAR_LOG_SENTENCE: &str = "Every call in the log is removed from this phone.";

// Menu and settings.
pub const MAIN_MENU: &str = "Menu";
pub const APPLICATIONS: &str = "Applications";
pub const NO_APPS: &str = "No applications";
/// Touch: the empty app launcher.
pub const NO_APPS_TOUCH: &str = "No apps";
pub const NO_APPS_HINT: &str = "Apps are added on the phone's web page.";
pub const CALL_FORWARD: &str = "Call Forward";
pub const FWD_ALWAYS: &str = "Always";
pub const FWD_BUSY: &str = "When busy";
pub const FWD_NO_ANSWER: &str = "No answer";
pub const FWD_NUMBER: &str = "Forward to";
/// Touch: the row under a forward rule's switch.
pub const FWD_CHANGE_NUMBER: &str = "Change number";
pub const DO_NOT_DISTURB: &str = "Do Not Disturb";
pub const SETTINGS: &str = "Settings";
pub const NETWORK: &str = "Network";
pub const ACCOUNTS: &str = "Accounts";
pub const DISPLAY: &str = "Display";
pub const SOUNDS: &str = "Sounds";
pub const RESET: &str = "Reset";
pub const ABOUT: &str = "About";
pub const STATUS: &str = "Status";
pub const BRIGHTNESS: &str = "Brightness";
pub const CONTRAST: &str = "Contrast";
pub const DIM_BACKLIGHT: &str = "Dim when idle";
pub const DIM_LEVEL: &str = "Dim level";
pub const BACKLIGHT_TIMEOUT: &str = "Backlight timeout";
pub const RINGTONE: &str = "Ringtone";
pub const THEME: &str = "Theme";
pub const RINGER_VOLUME: &str = "Ringer volume";
pub const ADDRESSING: &str = "Addressing";
pub const DHCP: &str = "DHCP";
pub const STATIC: &str = "Static";
pub const IP_ADDRESS: &str = "IP address";
pub const SUBNET_MASK: &str = "Subnet mask";
pub const GATEWAY: &str = "Gateway";
pub const DNS1: &str = "DNS 1";
pub const DNS2: &str = "DNS 2";
pub const DNS: &str = "DNS";
pub const VLAN: &str = "VLAN";
pub const VLAN_MODE: &str = "VLAN discovery";
pub const VLAN_ID: &str = "VLAN ID";
pub const VLAN_NONE: &str = "None";
pub const VLAN_LLDP: &str = "LLDP";
pub const VLAN_MANUAL: &str = "Manual";
pub const SATELLITE: &str = "Satellite";
pub const SATELLITE_STANDBY: &str = "Standby";
pub const SATELLITE_CONNECTING: &str = "Connecting\u{2026}";
pub const SATELLITE_CONNECTED: &str = "Connected";
pub const APPLY_NETWORK: &str = "Apply and restart network";
pub const RESTART_PHONE: &str = "Restart phone";
pub const FACTORY_RESET: &str = "Factory reset";
pub const REPROVISION: &str = "Reconfigure from server";
pub const FORGET_SERVER: &str = "Forget server";
pub const RESTART_Q: &str = "Restart the phone?";
pub const FACTORY_RESET_Q: &str = "Erase all settings and restart?";
pub const FORGET_SERVER_Q: &str = "Forget the server and set up again?";
/// Touch: what the questions' actions do, and their buttons.
pub const RESTART_SENTENCE: &str = "Any call in progress ends, and the phone starts again.";
pub const FORGET_SERVER_SENTENCE: &str =
    "The phone forgets its server and the settings the server gave it, and its setup starts again.";
pub const FACTORY_RESET_SENTENCE: &str =
    "Every setting on this phone is erased, and it restarts as it was new.";
pub const STORAGE_FAULT: &str = "Settings will not be saved";
pub const STORAGE_DAMAGED: &str =
    "The settings storage is damaged. A factory reset formats the storage.";
pub const STORAGE_ENCRYPTED: &str =
    "Stock firmware encrypted the settings storage. A factory reset formats the storage.";
pub const STORAGE_FULL: &str = "The settings storage is full. A factory reset formats the storage.";
pub const FORMAT_Q: &str =
    "Also erase stock's settings and certificates, keeping no copy, and restart?";
pub const FORMAT_SENTENCE: &str = "The settings storage is formatted, which also erases the stock firmware's settings and certificates. No copy is kept for a return to stock.";
pub const ERASE_AND_RESTART: &str = "Erase and restart";
pub const ROLLBACK_TITLE: &str = "Roll back firmware";
pub const ROLLBACK_SENTENCE: &str =
    "The phone goes back to the firmware it had before, and restarts.";
pub const MODEL: &str = "Model";
pub const VERSION: &str = "Version";
pub const MAC: &str = "MAC";
pub const HOSTNAME: &str = "Hostname";
pub const LINK: &str = "LAN port";
pub const PC_PORT: &str = "PC port";
pub const LINK_DOWN: &str = "Down";
pub const SERVER: &str = "Server";
pub const USER: &str = "User";
pub const REGISTERED: &str = "Registered";
pub const DISABLED: &str = "Disabled";
pub const BANK: &str = "Firmware bank";
pub const UPTIME: &str = "Uptime";
pub const MEMORY: &str = "Memory";
pub const DSP: &str = "DSP";
pub const TIME: &str = "Time";
pub const NOT_SET: &str = "Not set";
pub const LAST_REBOOT: &str = "Last restart";
pub const PROVISIONING: &str = "Provisioning";
pub const HEALTH: &str = "Subsystems";

// Paging.
pub const PAGING_TITLE: &str = "Paging";
pub const PAGE_ACTIVE: &str = "Page in progress";
pub const PAGE_RECEIVING: &str = "Page from";
pub const PAGE_SENDING: &str = "Paging";
pub const PAGE_BLOCKED: &str = "Page waiting";
pub const PAGE_STOP: &str = "Stop";
pub const NO_PAGE_GROUPS: &str = "No page groups";
/// Touch: under [`NO_PAGE_GROUPS`].
pub const NO_PAGE_GROUPS_HINT: &str =
    "Page groups are set up by your administrator, on the phone system.";

// Volume.
pub const VOL_HANDSET: &str = "Handset";
pub const VOL_HEADSET: &str = "Headset";
pub const VOL_SPEAKER: &str = "Speaker";
pub const VOL_RINGER: &str = "Ringer";

// Update.
pub const UPDATE_TITLE: &str = "Firmware Update";
pub const UPDATE_WARNING: &str = "Do not unplug the phone";
pub const UPD_RECEIVING: &str = "Receiving";
pub const UPD_CHECKING: &str = "Checking image";
pub const UPD_ERASING: &str = "Erasing";
pub const UPD_KERNEL: &str = "Writing kernel";
pub const UPD_ROOTFS: &str = "Writing system";
pub const UPD_VERIFYING: &str = "Verifying";
pub const UPD_COMMITTING: &str = "Finishing";
pub const UPD_COMPLETE: &str = "Update complete; restarting";
pub const UPD_FAILED: &str = "Update failed";
/// The new image runs and its trial is not yet confirmed.
pub const UPD_TRIAL: &str = "Firmware update in progress...";
pub const ADAPTER_UPDATING: &str = "Updating Wi-Fi adapter firmware...";
pub const ADAPTER_UPDATE_FAILED: &str = "Wi-Fi adapter update failed";
pub const ADAPTER_LOST: &str =
    "The adapter stopped answering during the update. The adapter keeps the old firmware.";
pub const ADAPTER_BAD_HASH: &str =
    "The new firmware arrived damaged. The adapter keeps the old firmware.";
pub const ADAPTER_TOO_LARGE: &str =
    "The new firmware does not fit in the adapter's flash. The adapter keeps the old firmware.";
pub const ADAPTER_WRONG_IMAGE: &str =
    "The new firmware is for another kind of adapter. The adapter keeps the old firmware.";
pub const ADAPTER_FLASH: &str =
    "The adapter could not write the new firmware to flash. The adapter keeps the old firmware.";
pub const ADAPTER_DROPPED: &str =
    "The adapter stopped the update. The adapter keeps the old firmware.";
pub const ADAPTER_TIMED_OUT: &str =
    "The update took longer than three minutes. The adapter keeps the old firmware.";
pub const ADAPTER_NO_RESTART: &str =
    "The adapter did not restart into the new firmware. The adapter keeps the old firmware.";
pub const ADAPTER_ROLLED_BACK: &str =
    "The new firmware did not start, so the adapter went back to the old firmware.";
pub const ADAPTER_NO_RETURN: &str =
    "The adapter did not answer after restarting into the new firmware.";
pub const TRIAL_PENDING: &str = "New firmware on trial";
pub const ROLLED_BACK: &str = "Firmware was rolled back";

pub const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
pub const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

// Bluetooth.
pub const BLUETOOTH: &str = "Bluetooth";
pub const BT_NO_CONTROLLER: &str = "No Bluetooth controller";
pub const BT_SEARCHING: &str = "Searching";
pub const BT_LOOKING: &str = "Looking for devices";
pub const BT_NONE_FOUND: &str = "No devices found";
pub const BT_PAIRING_MODE: &str = "Put the headset in pairing mode.";
pub const BT_PAIRING_MODE_SEARCH: &str = "Put the headset in pairing mode, then press Search.";
pub const BT_PAIRED_DEVICES: &str = "Paired devices";
pub const BT_AVAILABLE_DEVICES: &str = "Available devices";
pub const BT_CONNECTED: &str = "Connected";
pub const BT_NOT_CONNECTED: &str = "Not connected";
pub const BT_PAIRING: &str = "Pairing\u{2026}";
pub const BT_PAIR: &str = "Pair";
pub const BT_SEARCH: &str = "Search";
pub const BT_DISCONNECT: &str = "Disconnect";
pub const BT_FORGET: &str = "Forget";
pub const BT_PAIR_WITH: &str = "Pair with";
pub const BT_COMPARE: &str = "Pair if the headset shows this number.";
pub const BT_ASKS: &str = "This device asks to pair with the phone.";
pub const BT_TYPE_PIN: &str = "Type the headset's PIN, which is often 0000.";
/// Touch: the empty states, the search's button, and a paired headset's
/// screen.
pub const BT_NO_CONTROLLER_TOUCH: &str = "Bluetooth is not available";
pub const BT_NO_CONTROLLER_HINT: &str =
    "The phone did not find its Bluetooth controller. Restart the phone to try again.";
pub const BT_PAIRING_MODE_TAP: &str =
    "Put the headset in pairing mode, then tap Search for devices.";
pub const BT_SEARCH_DEVICES: &str = "Search for devices";
pub const BT_SEARCHING_BUTTON: &str = "Searching\u{2026}";
pub const BT_ADDRESS: &str = "Address";
pub const BT_FORGET_TITLE: &str = "Forget headset";
/// After the headset's name.
pub const BT_FORGET_SENTENCE: &str = "is unpaired from this phone. To use it again, pair it again.";
pub const BT_FORGET_DEVICE: &str = "Forget this headset";

// Wi-Fi.
pub const WIFI: &str = "Wi-Fi";
pub const ETHERNET: &str = "Ethernet";
pub const CONNECTION: &str = "Connection";
pub const WIFI_NETWORK: &str = "Wi-Fi network";
pub const SIGNAL: &str = "Signal";
pub const WIFI_UNAVAILABLE: &str = "Wi-Fi is not available";
pub const WIFI_UNAVAILABLE_HINT: &str =
    "The phone did not find its Wi-Fi hardware. Restart the phone to try again.";
pub const WIFI_SCANNING: &str = "Scanning";
pub const WIFI_SCAN: &str = "Scan";
/// Touch: the scan's button.
pub const WIFI_SCAN_NETWORKS: &str = "Scan for networks";
pub const WIFI_SCANNING_BUTTON: &str = "Scanning\u{2026}";
pub const WIFI_SAVED: &str = "Saved networks";
pub const WIFI_FOUND: &str = "Networks found";
pub const WIFI_LOOKING: &str = "Looking for networks\u{2026}";
pub const WIFI_NONE_FOUND: &str = "No networks found";
pub const WIFI_ADD_HIDDEN: &str = "Add hidden network";
pub const WIFI_JOIN: &str = "Join";
pub const WIFI_ON_ETHERNET: &str =
    "Using Ethernet. Saved networks are used when the cable is unplugged.";
pub const WIFI_NOT_CONNECTED: &str = "Not connected. Choose a network to join.";
/// Followed by the network's name.
pub const WIFI_CONNECTED_TO: &str = "Connected to";
pub const WIFI_CONNECTING_TO: &str = "Connecting to";
pub const WIFI_NO_NETWORK: &str = "No Wi-Fi network";
pub const WIFI_CONNECTED: &str = "Connected";
pub const WIFI_CONNECTING: &str = "Connecting\u{2026}";
pub const WIFI_FAILED: &str = "Failed";
pub const WIFI_OUT_OF_RANGE: &str = "Out of range";
pub const WIFI_UNSUPPORTED: &str = "Not supported";
pub const WIFI_WRONG_PASSPHRASE: &str = "Wrong passphrase";
pub const WIFI_NOT_FOUND: &str = "No saved network in range";
pub const WIFI_REJECTED: &str = "The network refused the phone";
pub const WIFI_NO_ADDRESS: &str = "Joined, but got no IP address";
pub const WIFI_COULD_NOT_CONNECT: &str = "Could not connect";
/// Followed by the network's name.
pub const WIFI_PASSPHRASE_FOR: &str = "Passphrase for";
pub const WIFI_PASSPHRASE_HINT: &str = "8 to 63 characters";
pub const WIFI_NAME: &str = "Network name";
pub const WIFI_SECURITY: &str = "Security";
pub const WIFI_WPA2: &str = "WPA2";
pub const WIFI_OPEN: &str = "None";
pub const WIFI_PASSPHRASE: &str = "Passphrase";
pub const WIFI_NOT_SET: &str = "Not set";
pub const WIFI_JOIN_NETWORK: &str = "Join network";
pub const WIFI_NAME_NEEDED: &str = "Name needed";
pub const WIFI_CHECK_PASSPHRASE: &str = "Check passphrase";
pub const WIFI_CONNECT_NOW: &str = "Connect now";
pub const WIFI_CHANGE_PASSPHRASE: &str = "Change passphrase";
pub const WIFI_IP_SETTINGS: &str = "IP settings";
pub const WIFI_FROM_SERVER: &str = "Set by the provisioning server";
pub const WIFI_CHECK_ADDRESSES: &str = "Check addresses";
pub const WIFI_FORGET: &str = "Forget network";
pub const WIFI_FORGET_TITLE: &str = "Forget network";
/// After the network's name.
pub const WIFI_FORGET_SENTENCE: &str =
    "is removed from this phone. To use it again, join it again.";
pub const WIFI_EXCELLENT: &str = "Excellent";
pub const WIFI_GOOD: &str = "Good";
pub const WIFI_FAIR: &str = "Fair";
pub const WIFI_WEAK: &str = "Weak";

// Touch (D80): the idle screen, the dialer, and the call screen.
pub const KEYPAD: &str = "Keypad";
pub const HIDE_KEYPAD: &str = "Hide Keypad";
pub const MUTE: &str = "Mute";
pub const LINE_AVAILABLE: &str = "Available";
pub const LINE_UNAVAILABLE: &str = "Unavailable";
// The idle screen in words.
pub const VOICEMAIL_TITLE: &str = "Voicemail";
pub const NO_VOICEMAIL_NUMBER: &str = "This phone's account has no voicemail number.";
pub const NO_ACCOUNT_TEXT: &str = "This phone has no account, so it cannot place calls.";
pub const NO_PHONE_ACCOUNT: &str = "No phone account";
pub const TAP_TO_SET_UP: &str = "Tap to set up";
pub const DND_IS_ON: &str = "Do Not Disturb is on";
pub const FORWARDING_ALL_TO: &str = "Forwarding all calls to";
pub const TURN_OFF: &str = "Turn off";
pub const ONE_MISSED_CALL: &str = "1 missed call";
pub const N_MISSED_CALLS: &str = "missed calls";
pub const NEW_VOICEMAIL: &str = "New voicemail";
pub const ONE_NEW_VOICEMAIL: &str = "1 new voicemail";
pub const N_NEW_VOICEMAILS: &str = "new voicemails";
pub const TAP_TO_LISTEN: &str = "Tap to listen";
// The call screen and the dialer.
pub const INCOMING_CALL_TITLE: &str = "Incoming call";
pub const ANSWER_ON_SPEAKER: &str = "Answer on speaker";
pub const ANSWER_ON_HEADSET: &str = "Answer on headset";
pub const ANSWER_ON_HANDSET: &str = "Answer on handset";
pub const ON_SPEAKER: &str = "On speaker";
pub const ON_HEADSET: &str = "On headset";
pub const SILENCE: &str = "Silence";
pub const DECLINE: &str = "Decline";
pub const RINGER_SILENCED: &str = "Ringer silenced";
pub const SEND_TO: &str = "Send to\u{2026}";
pub const TO_VOICEMAIL: &str = "To voicemail";
pub const END: &str = "End";
pub const MIC_ON_AGAIN: &str = "Microphone is on again";
pub const TRANSFER_NOW: &str = "Transfer now";
pub const ASK_FIRST: &str = "Ask first";
pub const COMPLETE_TRANSFER: &str = "Complete transfer";
pub const TRANSFER_WHOM_TO: &str = "to";
