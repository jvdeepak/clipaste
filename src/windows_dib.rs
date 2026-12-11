pub fn decode(dib_data: &[u8]) -> Option<image::DynamicImage> {
    // CF_DIB is a BITMAPINFOHEADER followed by pixel data
    // The image crate's BMP decoder expects a full BMP file header,
    // so we prepend a minimal BITMAPFILEHEADER
    if dib_data.len() < 40 {
        return None;
    }

    // Read BITMAPINFOHEADER fields
    let header_size = u32::from_le_bytes(dib_data[0..4].try_into().ok()?) as usize;
    let bits_per_pixel = u16::from_le_bytes(dib_data[14..16].try_into().ok()?);
    let compression = u32::from_le_bytes(dib_data[16..20].try_into().ok()?);

    // Calculate color table size
    let color_table_size = if bits_per_pixel <= 8 {
        (1 << bits_per_pixel) * 4
    } else if compression == 3 {
        // BI_BITFIELDS: 3 DWORD masks
        12
    } else {
        0
    };

    let pixel_offset = 14 + header_size + color_table_size; // 14 = BITMAPFILEHEADER
    let file_size = 14 + dib_data.len();

    // Build BMP file header (14 bytes)
    let mut bmp = Vec::with_capacity(file_size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(file_size as u32).to_le_bytes());
    bmp.extend_from_slice(&0u16.to_le_bytes()); // reserved1
    bmp.extend_from_slice(&0u16.to_le_bytes()); // reserved2
    bmp.extend_from_slice(&(pixel_offset as u32).to_le_bytes());
    bmp.extend_from_slice(dib_data);

    image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp).ok()
}
