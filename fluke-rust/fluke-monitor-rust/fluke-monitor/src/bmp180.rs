//! Driver mini BMP085/BMP180 (mode ultra high res, sama seperti default Adafruit).
use esp_idf_svc::hal::{
    delay::{FreeRtos, BLOCK},
    i2c::I2cDriver,
};
use esp_idf_svc::sys::EspError;

const ADDR: u8 = 0x77;
const OSS: u8 = 3;

pub struct Bmp180 {
    ac1: i64, ac2: i64, ac3: i64, ac4: i64, ac5: i64, ac6: i64,
    b1: i64, b2: i64, mc: i64, md: i64,
}

impl Bmp180 {
    /// None kalau sensor tidak ada / bukan BMP085/180.
    pub fn new(i2c: &mut I2cDriver) -> Option<Self> {
        let mut id = [0u8; 1];
        i2c.write_read(ADDR, &[0xD0], &mut id, 100).ok()?;
        if id[0] != 0x55 {
            return None;
        }
        let mut c = [0u8; 22];
        i2c.write_read(ADDR, &[0xAA], &mut c, 100).ok()?;
        let s = |i: usize| i16::from_be_bytes([c[i], c[i + 1]]) as i64;
        let u = |i: usize| u16::from_be_bytes([c[i], c[i + 1]]) as i64;
        Some(Self {
            ac1: s(0), ac2: s(2), ac3: s(4), ac4: u(6), ac5: u(8), ac6: u(10),
            b1: s(12), b2: s(14), mc: s(18), md: s(20),
        })
    }

    /// Tekanan dalam hPa.
    pub fn read_hpa(&self, i2c: &mut I2cDriver) -> Result<f32, EspError> {
        i2c.write(ADDR, &[0xF4, 0x2E], BLOCK)?;
        FreeRtos::delay_ms(10);
        let mut t = [0u8; 2];
        i2c.write_read(ADDR, &[0xF6], &mut t, BLOCK)?;
        let ut = u16::from_be_bytes(t) as i64;

        i2c.write(ADDR, &[0xF4, 0x34 + (OSS << 6)], BLOCK)?;
        FreeRtos::delay_ms(30);
        let mut p = [0u8; 3];
        i2c.write_read(ADDR, &[0xF6], &mut p, BLOCK)?;
        let up = i64::from(u32::from_be_bytes([0, p[0], p[1], p[2]]) >> (8 - OSS));

        // Rumus kompensasi dari datasheet
        let x1 = ((ut - self.ac6) * self.ac5) >> 15;
        let b5 = x1 + (self.mc << 11) / (x1 + self.md);
        let b6 = b5 - 4000;
        let x3 = ((self.b2 * ((b6 * b6) >> 12)) >> 11) + ((self.ac2 * b6) >> 11);
        let b3 = (((self.ac1 * 4 + x3) << OSS) + 2) / 4;
        let x1 = (self.ac3 * b6) >> 13;
        let x2 = (self.b1 * ((b6 * b6) >> 12)) >> 16;
        let x3 = (x1 + x2 + 2) >> 2;
        let b4 = (self.ac4 * (x3 + 32768)) >> 15;
        let b7 = (up - b3) * (50000 >> OSS);
        let p = (b7 * 2) / b4;
        let x1 = (((p >> 8) * (p >> 8)) * 3038) >> 16;
        let x2 = (-7357 * p) >> 16;
        Ok((p + ((x1 + x2 + 3791) >> 4)) as f32 / 100.0)
    }
}
