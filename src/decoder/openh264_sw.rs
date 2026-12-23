use super::{DecodedFrame, H264Decoder, PixelLayout};
use anyhow::{anyhow, Result};
use openh264::decoder::{Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;
use openh264::OpenH264API;

pub struct OpenH264Decoder {
    inner: Decoder,
}

impl OpenH264Decoder {
    pub fn new() -> Result<Self> {
        let cfg = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
        let inner = Decoder::with_api_config(OpenH264API::from_source(), cfg)
            .map_err(|e| anyhow!("OpenH264 init failed: {e:?}"))?;
        Ok(Self { inner })
    }
}

impl H264Decoder for OpenH264Decoder {
    fn name(&self) -> &'static str {
        "OpenH264 (CPU)"
    }

    fn decode(&mut self, _flags: u8, nal: &[u8], out: &mut DecodedFrame) -> Result<bool> {
        let Ok(Some(yuv)) = self.inner.decode(nal) else {
            return Ok(false);
        };
        let (w, h) = yuv.dimensions();
        if w == 0 || h == 0 {
            return Ok(false);
        }
        let (ys, us, vs) = yuv.strides();
        out.layout = Some(PixelLayout::I420);
        out.width = w;
        out.height = h;
        out.y_stride = ys;
        out.u_stride = us;
        out.v_stride = vs;
        out.y.clear();
        out.y.extend_from_slice(yuv.y());
        out.u.clear();
        out.u.extend_from_slice(yuv.u());
        out.v.clear();
        out.v.extend_from_slice(yuv.v());
        Ok(true)
    }
}
