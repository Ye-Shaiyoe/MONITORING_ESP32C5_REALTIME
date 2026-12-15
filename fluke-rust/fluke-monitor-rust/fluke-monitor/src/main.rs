mod bmp180;
mod lcd;

use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{sync_channel, Receiver},
    Arc,
};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use embedded_svc::{
    http::{client::Client, Status},
    io::Read,
    wifi::{ClientConfiguration, Configuration},
};
use esp_idf_svc::{
    eventloop::EspSystemEventLoop,
    hal::{
        delay::{FreeRtos, NON_BLOCK},
        gpio::AnyIOPin,
        i2c::{config::Config as I2cConfig, I2cDriver},
        peripherals::Peripherals,
        uart::{config::Config as UartConfig, UartDriver},
        units::Hertz,
    },
    handle::RawHandle,
    http::client::{Configuration as HttpConfig, EspHttpConnection},
    nvs::EspDefaultNvsPartition,
    sys,
    wifi::{BlockingWifi, EspWifi},
};
use log::{error, info, warn};

use crate::{bmp180::Bmp180, lcd::Lcd};

// Diambil dari environment variable saat build, jadi tidak ikut ke-commit
const SSID: &str = env!("WIFI_SSID");
const PASSWORD: &str = env!("WIFI_PASS");
const URL: &str = "https://sasa.id/kemendag/indo/indo/kirimdata5.php";

const BMP_INTERVAL: Duration = Duration::from_secs(5);

struct Payload {
    suhu: f32,
    kelembapan: f32,
    tekanan: f32,
}

type Wifi = BlockingWifi<EspWifi<'static>>;

fn main() -> Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

    let p = Peripherals::take()?;

    // I2C: SDA=8, SCL=9 (dipakai bareng LCD & BMP)
    let i2c_cfg = I2cConfig::new().baudrate(Hertz(100_000));
    let mut i2c = I2cDriver::new(p.i2c0, p.pins.gpio8, p.pins.gpio9, &i2c_cfg)?;

    let mut screen = Lcd::default();
    if let Err(e) = screen.init(&mut i2c) {
        warn!("[LCD] gagal init: {e}");
    }

    let bmp = Bmp180::new(&mut i2c);
    let mut tekanan = 0.0f32;
    match &bmp {
        Some(sensor) => {
            tekanan = sensor.read_hpa(&mut i2c).unwrap_or(0.0);
            info!("[BMP] OK, tekanan awal {tekanan:.2} hPa");
        }
        None => warn!("[BMP] tidak ditemukan, cek wiring & alamat 0x77"),
    }

    // UART1: TX=GPIO5, RX=GPIO4, 9600 8N1
    let uart = UartDriver::new(
        p.uart1,
        p.pins.gpio5,
        p.pins.gpio4,
        Option::<AnyIOPin>::None,
        Option::<AnyIOPin>::None,
        &UartConfig::new().baudrate(Hertz(9600)),
    )?;
    // Setara invert=true di Arduino (level RS-232 terbalik dari TTL)
    sys::esp!(unsafe {
        sys::uart_set_line_inverse(
            uart.port(),
            sys::uart_signal_inv_t_UART_SIGNAL_RXD_INV | sys::uart_signal_inv_t_UART_SIGNAL_TXD_INV,
        )
    })?;

    let sysloop = EspSystemEventLoop::take()?;
    let nvs = EspDefaultNvsPartition::take()?;
    let mut wifi = BlockingWifi::wrap(
        EspWifi::new(p.modem, sysloop.clone(), Some(nvs))?,
        sysloop,
    )?;
    sys::esp!(unsafe {
        sys::esp_netif_set_hostname(wifi.wifi().sta_netif().handle(), c"LAB_K46".as_ptr())
    })?;

    // Thread HTTP terpisah, antrean maksimal 5 (pengganti xQueue + xTaskCreate)
    let online = Arc::new(AtomicBool::new(false));
    let (tx, rx) = sync_channel::<Payload>(5);
    let online_http = online.clone();
    std::thread::Builder::new()
        .name("http".into())
        .stack_size(10 * 1024)
        .spawn(move || http_task(rx, online_http))?;

    let _ = screen.show(&mut i2c, 0, b"Scanning 5GHz...");
    let _ = screen.show(&mut i2c, 1, b"Tunggu...");
    if let Err(e) = connect_wifi(&mut wifi) {
        error!("[WiFi] gagal konek: {e}");
    }
    let _ = screen.init(&mut i2c);

    let mut mac = [0u8; 6];
    sys::esp!(unsafe {
        sys::esp_read_mac(mac.as_mut_ptr(), sys::esp_mac_type_t_ESP_MAC_WIFI_STA)
    })?;
    info!("[MAC] STA: {}", hex_mac(&mac));
    info!("[Fluke] menunggu data dari Fluke 1620A...");

    let (mut suhu, mut kelembapan) = (0.0f32, 0.0f32);
    let mut line = String::new();
    let mut last_lcd = Instant::now();
    let mut last_bmp = Instant::now();
    let mut last_send = Instant::now();
    let mut send_interval = Duration::from_secs(5);
    #[cfg(feature = "command-mode")]
    let mut last_query = Instant::now();

    loop {
        let connected = wifi.is_connected().unwrap_or(false);
        online.store(connected, Ordering::Relaxed);

        // LCD
        if last_lcd.elapsed() >= Duration::from_millis(100) {
            last_lcd = Instant::now();
            let top = if connected {
                wifi_row(wifi.wifi().get_rssi().unwrap_or(-90))
            } else {
                b"WiFi: TERPUTUS".to_vec()
            };
            let bottom = if bmp.is_some() {
                format!("{kelembapan:.1}|{suhu:.1}|{tekanan:.0}")
            } else {
                format!("T:{suhu:.1}C RH:{kelembapan:.1}%")
            };
            let _ = screen.show(&mut i2c, 0, &top);
            let _ = screen.show(&mut i2c, 1, bottom.as_bytes());
        }

        if !connected {
            if let Err(e) = connect_wifi(&mut wifi) {
                error!("[WiFi] reconnect gagal: {e}");
            }
        }

        // Tekanan
        if let Some(sensor) = &bmp {
            if last_bmp.elapsed() >= BMP_INTERVAL {
                last_bmp = Instant::now();
                match sensor.read_hpa(&mut i2c) {
                    Ok(p) if (700.0..=1100.0).contains(&p) => tekanan = p,
                    Ok(p) => warn!("[BMP] tekanan tidak wajar: {p:.2}"),
                    Err(e) => warn!("[BMP] gagal baca: {e}"),
                }
            }
        }

        // Serial Fluke
        let mut fresh = false;
        let mut buf = [0u8; 64];
        if let Ok(n) = uart.read(&mut buf, NON_BLOCK) {
            for &b in &buf[..n] {
                match b {
                    b'\n' => {
                        if let Some((t, rh)) = parse_fluke(&line) {
                            (suhu, kelembapan) = (t, rh);
                            fresh = true;
                        }
                        line.clear();
                    }
                    b'\r' => {}
                    _ if line.len() < 96 => line.push(b as char),
                    _ => {}
                }
            }
        }

        // Kirim ke server
        if fresh && last_send.elapsed() >= send_interval {
            last_send = Instant::now();
            let jitter = unsafe { sys::esp_random() } % 2001;
            send_interval = Duration::from_millis(u64::from(5000 + jitter));

            let fluke_ok =
                (10.0..=35.0).contains(&suhu) && (35.0..=90.0).contains(&kelembapan);
            let bmp_ok = bmp.is_none() || (800.0..=1100.0).contains(&tekanan);

            if !(fluke_ok && bmp_ok) {
                warn!("[Filter] di luar range T:{suhu:.1} RH:{kelembapan:.1} P:{tekanan:.1}");
            } else if tx.try_send(Payload { suhu, kelembapan, tekanan }).is_err() {
                warn!("[HTTP] queue penuh, skip");
            } else {
                info!("[HTTP] antri T:{suhu:.1} RH:{kelembapan:.1} P:{tekanan:.1}");
            }
        }

        #[cfg(feature = "command-mode")]
        if last_query.elapsed() >= Duration::from_secs(10) {
            last_query = Instant::now();
            if let Err(e) = uart.write(b"MEAS? 1\r\n") {
                warn!("[Fluke] gagal query: {e}");
            }
        }

        FreeRtos::delay_ms(10);
    }
}

/// Scan dulu, kunci ke AP 5GHz kalau ada; kalau tidak, konek biasa.
fn connect_wifi(wifi: &mut Wifi) -> Result<()> {
    let _ = wifi.disconnect();

    let mut cfg = ClientConfiguration {
        ssid: SSID.try_into().map_err(|_| anyhow!("SSID kepanjangan"))?,
        password: PASSWORD.try_into().map_err(|_| anyhow!("password kepanjangan"))?,
        ..Default::default()
    };
    wifi.set_configuration(&Configuration::Client(cfg.clone()))?;
    wifi.start()?;

    let found = wifi
        .scan()?
        .into_iter()
        .find(|ap| ap.ssid.as_str() == SSID && ap.channel >= 36);
    match found {
        Some(ap) => {
            info!("[WiFi] 5GHz CH:{} BSSID:{}", ap.channel, hex_mac(&ap.bssid));
            cfg.channel = Some(ap.channel);
            cfg.bssid = Some(ap.bssid);
            wifi.set_configuration(&Configuration::Client(cfg))?;
        }
        None => info!("[WiFi] 5GHz tidak ditemukan, konek biasa"),
    }

    wifi.connect()?;
    wifi.wait_netif_up()?;
    let ip = wifi.wifi().sta_netif().get_ip_info()?.ip;
    info!("[WiFi] terhubung, IP {ip}");
    Ok(())
}

fn hex_mac(mac: &[u8; 6]) -> String {
    mac.map(|b| format!("{b:02X}")).join(":")
}

/// Baris atas: ikon WiFi, 5 bar sinyal, lalu RSSI.
fn wifi_row(rssi: i32) -> Vec<u8> {
    let bars = ((rssi + 90) * 5 / 60).clamp(0, 5) as u8;
    let mut row = vec![lcd::CHAR_WIFI, b' '];
    row.extend((1..=5).map(|k| if k <= bars { k } else { lcd::CHAR_EMPTY }));
    row.extend(format!("{rssi:>3}dBm").bytes());
    row
}

/// Contoh: "07-23-2026 08:31:30, 23.19,C,  50.5,%,  0,C,  0,%"
/// kolom 1 = suhu, kolom 3 = RH.
fn parse_fluke(line: &str) -> Option<(f32, f32)> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    info!("[Fluke] Raw: {line:?}");

    let fields: Vec<&str> = line.split(',').map(str::trim).collect();
    if fields.len() < 4 {
        warn!("[Fluke] format tidak dikenali, skip");
        return None;
    }
    let t: f32 = fields[1].parse().ok()?;
    let rh: f32 = fields[3].parse().ok()?;
    if !(-40.0..=100.0).contains(&t) || !(0.0..=100.0).contains(&rh) {
        warn!("[Fluke] nilai tidak wajar T:{t} RH:{rh}");
        return None;
    }
    info!("[Fluke] suhu {t:.3} C, RH {rh:.2}%");
    Some((t, rh))
}

fn http_task(rx: Receiver<Payload>, online: Arc<AtomicBool>) {
    for p in rx {
        if !online.load(Ordering::Relaxed) {
            warn!("[HTTP] skip, WiFi putus");
            continue;
        }
        match send(&p) {
            Ok((code, body)) => info!("[HTTP] OK {code}: {body}"),
            Err(e) => error!("[HTTP] ERR: {e}"),
        }
    }
}

fn send(p: &Payload) -> Result<(u16, String)> {
    let url = format!(
        "{URL}?suhu={:.1}&kelembapan={:.1}&tekanan={:.1}",
        p.suhu, p.kelembapan, p.tekanan
    );
    let mut client = Client::wrap(EspHttpConnection::new(&HttpConfig {
        timeout: Some(Duration::from_secs(10)),
        // verifikasi sertifikat TLS pakai bundle bawaan ESP-IDF
        crt_bundle_attach: Some(sys::esp_crt_bundle_attach),
        ..Default::default()
    })?);

    let mut response = client.get(&url)?.submit()?;
    let code = response.status();
    let mut buf = [0u8; 256];
    let n = response.read(&mut buf).map_err(|e| anyhow!("{e:?}"))?;
    Ok((code, String::from_utf8_lossy(&buf[..n]).into_owned()))
}
