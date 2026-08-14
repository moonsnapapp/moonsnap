//! Frame row-copy operations for the capture hot path.

const BGRA_BYTES_PER_PIXEL: usize = 4;

/// Row order requested by a frame consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameRowOrder {
    /// First output row is the top of the image (canvas/GIF convention).
    TopDown,
    /// First output row is the bottom of the image (raw Media Foundation convention).
    BottomUp,
}

/// Copy mapped BGRA rows into a tightly packed frame in the requested order.
///
/// D3D readback must already copy mapped staging memory into an owned `Vec` before
/// the texture is unmapped. Applying row order during that mandatory copy avoids
/// a second full-frame vertical-flip pass in the MP4 recording loop.
pub fn copy_bgra_rows(
    data: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    row_order: FrameRowOrder,
) -> Result<Vec<u8>, String> {
    let row_size = (width as usize)
        .checked_mul(BGRA_BYTES_PER_PIXEL)
        .ok_or_else(|| format!("BGRA row size overflow for width {width}"))?;
    let stride = stride as usize;
    if stride < row_size {
        return Err(format!(
            "BGRA stride is too small: received {stride} bytes, expected at least {row_size} for width {width}"
        ));
    }

    let frame_size = row_size
        .checked_mul(height as usize)
        .ok_or_else(|| format!("BGRA frame size overflow for {width}x{height}"))?;
    let mapped_size = if height == 0 {
        0
    } else {
        stride
            .checked_mul(height as usize - 1)
            .and_then(|last_row_start| last_row_start.checked_add(row_size))
            .ok_or_else(|| format!("BGRA mapped size overflow for {width}x{height}"))?
    };

    if data.len() < mapped_size {
        return Err(format!(
            "BGRA frame is too small: received {} bytes, expected {mapped_size} for {width}x{height} with stride {stride}",
            data.len()
        ));
    }

    if row_order == FrameRowOrder::TopDown && stride == row_size {
        return Ok(data[..frame_size].to_vec());
    }

    let mut output = Vec::with_capacity(frame_size);
    match row_order {
        FrameRowOrder::TopDown => {
            for row in 0..height as usize {
                let start = row * stride;
                output.extend_from_slice(&data[start..start + row_size]);
            }
        },
        FrameRowOrder::BottomUp => {
            for row in (0..height as usize).rev() {
                let start = row * stride;
                output.extend_from_slice(&data[start..start + row_size]);
            }
        },
    }

    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_tightly_packed_top_down_frame() {
        let frame = vec![
            1, 1, 1, 1, // row 0
            2, 2, 2, 2, // row 1
        ];

        let copied =
            copy_bgra_rows(&frame, 1, 2, 4, FrameRowOrder::TopDown).expect("valid BGRA frame");

        assert_eq!(copied, frame);
    }

    #[test]
    fn copies_bottom_up_while_removing_stride_padding() {
        let frame = vec![
            1, 1, 1, 1, // row 0
            9, 9, 9, 9, // row 0 padding
            2, 2, 2, 2, // row 1
            8, 8, 8, 8, // row 1 padding
            3, 3, 3, 3, // row 2
            7, 7, 7, 7, // row 2 padding
        ];

        let copied =
            copy_bgra_rows(&frame, 1, 3, 8, FrameRowOrder::BottomUp).expect("valid BGRA frame");

        assert_eq!(
            copied,
            vec![
                3, 3, 3, 3, // former row 2
                2, 2, 2, 2, // former row 1
                1, 1, 1, 1, // former row 0
            ]
        );
    }

    #[test]
    fn rejects_truncated_bgra_frame() {
        let frame = vec![0; 11];

        let error = copy_bgra_rows(&frame, 1, 2, 8, FrameRowOrder::TopDown)
            .expect_err("truncated frame must be rejected");

        assert!(error.contains("received 11 bytes, expected 12"));
    }
}
