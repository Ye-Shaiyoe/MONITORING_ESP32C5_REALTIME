//! Driver mini LCD 16x2 HD44780 lewat backpack I2C PCF8574.
use esp_idf_svc::hal::{
    delay::{Ets, FreeRtos, BLOCK},
    i2c::I2cDriver,
};
use esp_idf_svc::sys::EspError;

const ADDR: u8 = 0x27;
const RS: u8 = 0x01;
const EN: u8 = 0x04;
const BACKLIGHT: u8 = 0x08;

const WIFI_ICON: [u8; 8] = [0x1C, 0x0A, 0x11, 0x00, 0x04, 0x00, 0x04, 0x00];
pub const CHAR_WIFI: u8 = 0;
pub const CHAR_EMPTY: u8 = 6;

#[derive(Default)]
pub struct Lcd {
    cache: [[u8; 16]; 2],
}

impl Lcd {
    pub fn init(&mut self, i2c: &mut I2cDriver) -> Result<(), EspError> {
        self.cache = [[0xFF; 16]; 2]; // paksa gambar ulang
        FreeRtos::delay_ms(50);
        for nibble in [0x30, 0x30, 0x30, 0x20] {
            nibble_out(i2c, nibble, 0)?;
            FreeRtos::delay_ms(5);
        }
        for cmd in [0x28, 0x0C, 0x01, 0x06] {
            byte_out(i2c, cmd, 0)?;
            FreeRtos::delay_ms(2);
        }

        self.create_char(i2c, CHAR_WIFI, &WIFI_ICON)?;
        // char 1..=5: bar sinyal makin tinggi
        for level in 1..=5u8 {
            let mut glyph = [0u8; 8];
            let height = if level == 1 { 1 } else { level as usize };
            glyph[8 - height..].fill(0x1F);
            self.create_char(i2c, level, &glyph)?;
        }
        self.create_char(i2c, CHAR_EMPTY, &[0; 8])
    }

    fn create_char(&self, i2c: &mut I2cDriver, slot: u8, glyph: &[u8; 8]) -> Result<(), EspError> {
        byte_out(i2c, 0x40 | (slot << 3), 0)?;
        glyph.iter().try_for_each(|&row| byte_out(i2c, row, RS))
    }

    /// Tulis satu baris (dipad spasi), hanya kalau isinya berubah.
    pub fn show(&mut self, i2c: &mut I2cDriver, row: usize, text: &[u8]) -> Result<(), EspError> {
        let mut line = [b' '; 16];
        let len = text.len().min(16);
        line[..len].copy_from_slice(&text[..len]);
        if self.cache[row] == line {
            return Ok(());
        }
        byte_out(i2c, 0x80 | (row as u8 * 0x40), 0)?;
        line.iter().try_for_each(|&c| byte_out(i2c, c, RS))?;
        self.cache[row] = line;
        Ok(())
    }
}

fn byte_out(i2c: &mut I2cDriver, value: u8, mode: u8) -> Result<(), EspError> {
    nibble_out(i2c, value & 0xF0, mode)?;
    nibble_out(i2c, value << 4, mode)
}

fn nibble_out(i2c: &mut I2cDriver, nibble: u8, mode: u8) -> Result<(), EspError> {
    let data = nibble | mode | BACKLIGHT;
    i2c.write(ADDR, &[data | EN], BLOCK)?;
    Ets::delay_us(1);
    i2c.write(ADDR, &[data], BLOCK)?;
    Ets::delay_us(50);
    Ok(())
}
