//! The Wi-Fi station: the phone's scans, joins, and leaves, and the status
//! the phone follows.

use core::future::pending;
use core::pin::pin;

use embassy_futures::select::{Either3, Either4, select3, select4};
use embassy_time::{Duration, Timer, with_timeout};
use esp_radio::wifi::scan::{ScanConfig, ScanTypeConfig};
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{
    AuthenticationMethod, AuthenticationMethodConfig, Config, ConnectionError, DisconnectReason,
    Password, Ssid, WifiController, WifiError,
};
use heapless::Vec;
use opendeskphone_espwifi::{
    Reason, Security, State, Status, channel, channel_to_freq, freq_to_channel,
};

use crate::link::{self, COMMANDS, Command, JoinCommand, RESET, WIFI_OUT, WifiOut};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const STATUS_INTERVAL: Duration = Duration::from_secs(1);

pub async fn run(controller: WifiController<'static>) -> ! {
    let mut sta = Station {
        ctl: controller,
        status: Status::default(),
        next: None,
    };
    loop {
        sta.step().await;
    }
}

struct Station {
    ctl: WifiController<'static>,
    status: Status,
    /// A command that arrived while joining.
    next: Option<Command>,
}

fn security(auth: Option<AuthenticationMethod>) -> Security {
    match auth {
        Some(AuthenticationMethod::None) => Security::Open,
        // The station uses WPA2 with an access point that also offers WPA
        // or WPA3.
        Some(
            AuthenticationMethod::Wpa2Personal
            | AuthenticationMethod::WpaWpa2Personal
            | AuthenticationMethod::Wpa2Wpa3Personal,
        ) => Security::Wpa2Psk,
        _ => Security::Unsupported,
    }
}

fn code(r: DisconnectReason) -> u16 {
    use DisconnectReason as R;
    match r {
        R::Unspecified => 1,
        R::AuthenticationExpired => 2,
        R::AuthenticationLeave => 3,
        R::DisassociatedDueToInactivity => 4,
        R::AssociationTooMany => 5,
        R::Class2FrameFromNonAuthenticatedStation => 6,
        R::Class3FrameFromNonAssociatedStation => 7,
        R::AssociationLeave => 8,
        R::AssociationNotAuthenticated => 9,
        R::DisassociatedPowerCapabilityBad => 10,
        R::DisassociatedUnsupportedChannel => 11,
        R::BssTransitionDisassociated => 12,
        R::IeInvalid => 13,
        R::MicFailure => 14,
        R::FourWayHandshakeTimeout => 15,
        R::GroupKeyUpdateTimeout => 16,
        R::IeIn4wayDiffers => 17,
        R::GroupCipherInvalid => 18,
        R::PairwiseCipherInvalid => 19,
        R::AkmpInvalid => 20,
        R::UnsupportedRsnIeVersion => 21,
        R::InvalidRsnIeCapabilities => 22,
        R::_802_1xAuthenticationFailed => 23,
        R::CipherSuiteRejected => 24,
        R::TdlsPeerUnreachable => 25,
        R::TdlsUnspecified => 26,
        R::SspRequestedDisassociation => 27,
        R::NoSspRoamingAgreement => 28,
        R::BadCipherOrAkm => 29,
        R::NotAuthorizedThisLocation => 30,
        R::ServiceChangePercludesTs => 31,
        R::UnspecifiedQos => 32,
        R::NotEnoughBandwidth => 33,
        R::MissingAcks => 34,
        R::ExceededTxOp => 35,
        R::StationLeaving => 36,
        R::EndBlockAck => 37,
        R::UnknownBlockAck => 38,
        R::Timeout => 39,
        R::PeerInitiated => 46,
        R::AccessPointInitiatedDisassociation => 47,
        R::InvalidFtActionFrameCount => 48,
        R::InvalidPmkid => 49,
        R::InvalidMde => 50,
        R::InvalidFte => 51,
        R::TransmissionLinkEstablishmentFailed => 67,
        R::AlterativeChannelOccupied => 68,
        R::BeaconTimeout => 200,
        R::NoAccessPointFound => 201,
        R::AuthenticationFailed => 202,
        R::AssociationFailed => 203,
        R::HandshakeTimeout => 204,
        R::ConnectionFailed => 205,
        R::AccessPointTsfReset => 206,
        R::Roaming => 207,
        R::AssociationComebackTimeTooLong => 208,
        R::SaQueryTimeout => 209,
        R::NoAccessPointFoundWithCompatibleSecurity => 210,
        R::NoAccessPointFoundInAuthmodeThreshold => 211,
        R::NoAccessPointFoundInRssiThreshold => 212,
        _ => 0,
    }
}

fn classify(r: DisconnectReason) -> Reason {
    use DisconnectReason as R;
    match r {
        // A wrong passphrase fails the 4-way handshake: the access point
        // never sends its third message.
        R::FourWayHandshakeTimeout | R::HandshakeTimeout | R::MicFailure => Reason::WrongPassphrase,
        R::NoAccessPointFound
        | R::NoAccessPointFoundWithCompatibleSecurity
        | R::NoAccessPointFoundInAuthmodeThreshold
        | R::NoAccessPointFoundInRssiThreshold => Reason::NotFound,
        _ => Reason::Rejected,
    }
}

impl Station {
    async fn send_status(&mut self) {
        self.refresh_rssi();
        WIFI_OUT.send(WifiOut::Status(self.status)).await;
    }

    fn refresh_rssi(&mut self) {
        if self.status.state == State::Connected
            && let Ok(r) = self.ctl.rssi()
        {
            self.status.rssi = r.clamp(-128, 127) as i8;
        }
    }

    fn ended(&mut self, reason: Reason, code: u16) {
        self.status.state = State::Disconnected;
        self.status.bssid = [0; 6];
        self.status.rssi = 0;
        self.status.freq_mhz = 0;
        self.status.reason = reason;
        self.status.code = code;
    }

    async fn step(&mut self) {
        if let Some(c) = self.next.take() {
            return self.command(c).await;
        }
        let ctl = &self.ctl;
        let connected = self.status.state == State::Connected;
        let lost = async {
            if connected {
                ctl.wait_for_disconnect_async().await
            } else {
                pending().await
            }
        };
        match select4(
            COMMANDS.receive(),
            RESET.wait(),
            Timer::after(STATUS_INTERVAL),
            lost,
        )
        .await
        {
            Either4::First(c) => {
                link::release(channel::WIFI);
                self.command(c).await;
            }
            Either4::Second(()) => self.reset().await,
            Either4::Third(()) => {
                self.refresh_rssi();
                let _ = WIFI_OUT.try_send(WifiOut::Status(self.status));
            }
            Either4::Fourth(Ok(info)) => {
                log::info!("Wi-Fi: lost {:?}: {:?}", info.ssid, info.reason);
                self.ended(Reason::Lost, code(info.reason));
                self.send_status().await;
            }
            Either4::Fourth(Err(_)) => {}
        }
    }

    /// Leave the network, if any, and start over: the phone did.
    async fn reset(&mut self) {
        self.leave().await;
        self.status = Status::default();
        self.next = None;
        let _ = WIFI_OUT.try_send(WifiOut::Status(self.status));
    }

    async fn leave(&mut self) {
        if self.status.state != State::Disconnected {
            let _ = self.ctl.disconnect_async().await;
            log::info!("Wi-Fi: left the network");
        }
    }

    /// The phone sends a command again until a status shows it.
    fn seen(&self, c: &Command) -> bool {
        match c {
            Command::Scan { id, .. } => *id == self.status.scan,
            Command::Join(JoinCommand { id, .. }) | Command::Leave { id } => {
                *id == self.status.command
            }
        }
    }

    async fn command(&mut self, c: Command) {
        if self.seen(&c) {
            let _ = WIFI_OUT.try_send(WifiOut::Status(self.status));
            return;
        }
        match c {
            Command::Scan { id, ssid } => self.scan(id, &ssid).await,
            Command::Join(j) => self.join(j).await,
            Command::Leave { id } => {
                self.status.command = id;
                self.leave().await;
                self.ended(Reason::Left, 0);
                self.send_status().await;
            }
        }
    }

    async fn scan(&mut self, id: u8, ssid: &[u8]) {
        // ESP-IDF's dwell: the driver's default of 10 to 20 ms per channel
        // misses access points.
        let dwell = ScanTypeConfig::Active {
            min: esp_hal::time::Duration::ZERO,
            max: esp_hal::time::Duration::from_millis(120),
        };
        let mut config = ScanConfig::default().with_scan_type(dwell);
        if !ssid.is_empty()
            && let Ok(s) = Ssid::try_from(ssid)
        {
            config = config.with_ssid(s);
        }
        match self.ctl.scan_async(&config).await {
            Ok(aps) => {
                for ap in aps {
                    WIFI_OUT
                        .send(WifiOut::ScanResult {
                            id,
                            bssid: ap.bssid,
                            rssi: ap.signal_strength,
                            freq_mhz: channel_to_freq(ap.channel),
                            security: security(ap.auth_method),
                            // The driver gives an SSID that is not UTF-8 only
                            // up to its first invalid byte.
                            ssid: Vec::from_slice(ap.ssid.as_str().as_bytes()).unwrap_or_default(),
                        })
                        .await;
                }
            }
            Err(e) => log::warn!("Wi-Fi: scan: {e:?}"),
        }
        self.status.scan = id;
        self.send_status().await;
    }

    async fn join(&mut self, j: JoinCommand) {
        self.status.command = j.id;
        self.ended(Reason::None, 0);
        self.status.state = State::Connecting;
        self.send_status().await;
        let auth = match j.security {
            Security::Open => AuthenticationMethodConfig::Open,
            _ => match Password::try_from(j.passphrase.as_slice()) {
                Ok(p) => AuthenticationMethodConfig::Wpa2Personal(p),
                Err(_) => return self.fail(Reason::WrongPassphrase, 0).await,
            },
        };
        let Ok(ssid) = Ssid::try_from(j.ssid.as_slice()) else {
            return self.fail(Reason::NotFound, 0).await;
        };
        // The driver probes for the configured SSID by name, so a hidden
        // network needs nothing more.
        let _ = j.hidden;
        let mut station = StationConfig::default()
            .with_ssid(ssid)
            .with_authentication(auth);
        if let Some(b) = j.bssid {
            station = station.with_bssid(b);
        }
        let channel = freq_to_channel(j.freq_mhz);
        if channel != 0 {
            station = station.with_channel(channel);
        }
        if let Err(e) = self.ctl.set_config(&Config::Station(station)) {
            log::warn!("Wi-Fi: configuring the station: {e:?}");
            let reason = if e == WifiError::InvalidPassword {
                Reason::WrongPassphrase
            } else {
                Reason::Rejected
            };
            return self.fail(reason, 0).await;
        }
        let result = {
            let mut connect = pin!(with_timeout(CONNECT_TIMEOUT, self.ctl.connect_async()));
            loop {
                match select3(&mut connect, COMMANDS.receive(), RESET.wait()).await {
                    Either3::Second(c) if matches!(&c, Command::Join(n) if n.id == j.id) => {
                        link::release(channel::WIFI)
                    }
                    // A scan waits for the join.
                    Either3::Second(c @ Command::Scan { .. }) => {
                        link::release(channel::WIFI);
                        self.next = Some(c);
                    }
                    r => break r,
                }
            }
        };
        match result {
            Either3::First(Ok(Ok(info))) => {
                log::info!(
                    "Wi-Fi: joined {:?} at {:02x?}, channel {}",
                    info.ssid,
                    info.bssid,
                    info.channel
                );
                self.status.state = State::Connected;
                self.status.bssid = info.bssid;
                self.status.freq_mhz = channel_to_freq(info.channel);
                self.send_status().await;
            }
            Either3::First(Ok(Err(ConnectionError::Failed(info)))) => {
                log::info!("Wi-Fi: joining {:?} failed: {:?}", info.ssid, info.reason);
                self.fail(classify(info.reason), code(info.reason)).await;
            }
            Either3::First(Ok(Err(e))) => {
                log::warn!("Wi-Fi: joining: {e:?}");
                self.fail(Reason::Rejected, 0).await;
            }
            Either3::First(Err(_)) => {
                let _ = self.ctl.disconnect_async().await;
                self.fail(Reason::Rejected, 0).await;
            }
            Either3::Second(c) => {
                link::release(channel::WIFI);
                let _ = self.ctl.disconnect_async().await;
                self.ended(Reason::Left, 0);
                self.send_status().await;
                self.next = Some(c);
            }
            Either3::Third(()) => {
                let _ = self.ctl.disconnect_async().await;
                self.status.state = State::Disconnected;
                self.reset().await;
            }
        }
    }

    async fn fail(&mut self, reason: Reason, code: u16) {
        self.ended(reason, code);
        self.send_status().await;
    }
}
