use std::sync::{Mutex, OnceLock};

use anyhow::{bail, Result};
use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;
use gstreamer_base::subclass::prelude::*;
use gstreamer_base::subclass::BaseTransformMode;
use gstreamer_base::{BaseTransform, BASE_TRANSFORM_FLOW_DROPPED};

pub const SCORE_GATE_ELEMENT: &str = "scoregate";
pub const SCORE_GATE_NAME: &str = "score_gate";

static ELEMENT_REGISTRATION: OnceLock<std::result::Result<(), String>> = OnceLock::new();

pub fn register_score_gate() -> Result<()> {
    let result = ELEMENT_REGISTRATION.get_or_init(|| {
        if gst::init().is_err() {
            return Err("cannot initialize GStreamer for score gating".to_string());
        }
        if gst::ElementFactory::find(SCORE_GATE_ELEMENT).is_some() {
            return Ok(());
        }
        gst::Element::register(
            None,
            SCORE_GATE_ELEMENT,
            gst::Rank::NONE,
            ScoreGate::static_type(),
        )
        .map_err(|error| format!("cannot register the built-in scoregate element: {error}"))
    });
    match result {
        Ok(()) => Ok(()),
        Err(message) => bail!("{message}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TensorKind {
    Float32,
    Float64,
    Int32,
    Uint32,
    Int16,
    Uint16,
    Int8,
    Uint8,
    Int64,
    Uint64,
}

impl TensorKind {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().replace('-', "").as_str() {
            "float32" | "float" => Some(Self::Float32),
            "float64" | "double" => Some(Self::Float64),
            "int32" => Some(Self::Int32),
            "uint32" => Some(Self::Uint32),
            "int16" => Some(Self::Int16),
            "uint16" => Some(Self::Uint16),
            "int8" => Some(Self::Int8),
            "uint8" => Some(Self::Uint8),
            "int64" => Some(Self::Int64),
            "uint64" => Some(Self::Uint64),
            _ => None,
        }
    }
}

fn first_tensor_value(memory: &gst::MemoryRef, kind: TensorKind) -> Option<f32> {
    let map = memory.map_readable().ok()?;
    let bytes = map.as_slice();
    let value = match kind {
        TensorKind::Float32 => f32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?),
        TensorKind::Float64 => f64::from_ne_bytes(bytes.get(..8)?.try_into().ok()?) as f32,
        TensorKind::Int32 => i32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?) as f32,
        TensorKind::Uint32 => u32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?) as f32,
        TensorKind::Int16 => i16::from_ne_bytes(bytes.get(..2)?.try_into().ok()?) as f32,
        TensorKind::Uint16 => u16::from_ne_bytes(bytes.get(..2)?.try_into().ok()?) as f32,
        TensorKind::Int8 => *bytes.first()? as i8 as f32,
        TensorKind::Uint8 => f32::from(*bytes.first()?),
        TensorKind::Int64 => i64::from_ne_bytes(bytes.get(..8)?.try_into().ok()?) as f32,
        TensorKind::Uint64 => u64::from_ne_bytes(bytes.get(..8)?.try_into().ok()?) as f32,
    };
    Some(value)
}

mod imp {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    pub struct ScoreGate {
        score_tensor_index: AtomicU32,
        threshold_bits: AtomicU64,
        dropped_frames: AtomicU64,
        runtime: Mutex<ScoreRuntime>,
    }

    #[derive(Default)]
    struct ScoreRuntime {
        kind: Option<TensorKind>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ScoreGate {
        const NAME: &'static str = "PharusScoreGate";
        type Type = super::ScoreGate;
        type ParentType = BaseTransform;

        fn new() -> Self {
            Self {
                score_tensor_index: AtomicU32::new(0),
                threshold_bits: AtomicU64::new(0.0f64.to_bits()),
                dropped_frames: AtomicU64::new(0),
                runtime: Mutex::new(ScoreRuntime::default()),
            }
        }
    }

    impl ObjectImpl for ScoreGate {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecUInt::builder("score-tensor-index")
                        .blurb(
                            "Zero-based tensor index holding the score in the muxed tensor stream",
                        )
                        .default_value(0)
                        .minimum(0)
                        .maximum(256)
                        .build(),
                    glib::ParamSpecDouble::builder("threshold")
                        .blurb("Minimum score required for the frame to pass")
                        .default_value(0.0)
                        .minimum(0.0)
                        .maximum(1.0)
                        .build(),
                    glib::ParamSpecUInt64::builder("dropped-frames")
                        .blurb("Frames dropped by this score gate")
                        .read_only()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "score-tensor-index" => {
                    if let Ok(value) = value.get::<u32>() {
                        self.score_tensor_index.store(value, Ordering::Relaxed);
                    }
                }
                "threshold" => {
                    if let Ok(value) = value.get::<f64>() {
                        self.threshold_bits
                            .store(value.to_bits(), Ordering::Relaxed);
                    }
                }
                _ => {}
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "score-tensor-index" => self.score_tensor_index.load(Ordering::Relaxed).to_value(),
                "threshold" => {
                    f64::from_bits(self.threshold_bits.load(Ordering::Relaxed)).to_value()
                }
                "dropped-frames" => self.dropped_frames.load(Ordering::Relaxed).to_value(),
                _ => unreachable!("unknown scoregate property"),
            }
        }
    }

    impl GstObjectImpl for ScoreGate {}

    impl ElementImpl for ScoreGate {
        fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
            static METADATA: OnceLock<gst::subclass::ElementMetadata> = OnceLock::new();
            Some(METADATA.get_or_init(|| {
                gst::subclass::ElementMetadata::new(
                    "Pharus Score Gate",
                    "Filter/Tensor",
                    "Drops muxed tensor frames whose score tensor value is below the threshold",
                    "Pharus",
                )
            }))
        }

        fn pad_templates() -> &'static [gst::PadTemplate] {
            static PAD_TEMPLATES: OnceLock<Vec<gst::PadTemplate>> = OnceLock::new();
            PAD_TEMPLATES.get_or_init(|| {
                let caps = gst::Caps::new_any();
                vec![
                    gst::PadTemplate::new(
                        "sink",
                        gst::PadDirection::Sink,
                        gst::PadPresence::Always,
                        &caps,
                    )
                    .unwrap(),
                    gst::PadTemplate::new(
                        "src",
                        gst::PadDirection::Src,
                        gst::PadPresence::Always,
                        &caps,
                    )
                    .unwrap(),
                ]
            })
        }
    }

    impl BaseTransformImpl for ScoreGate {
        const MODE: BaseTransformMode = BaseTransformMode::AlwaysInPlace;
        const PASSTHROUGH_ON_SAME_CAPS: bool = false;
        const TRANSFORM_IP_ON_PASSTHROUGH: bool = false;

        fn set_caps(
            &self,
            incaps: &gst::Caps,
            outcaps: &gst::Caps,
        ) -> std::result::Result<(), gst::LoggableError> {
            let structure = incaps.structure(0).ok_or_else(|| {
                gst::loggable_error!(gst::CAT_RUST, "scoregate needs tensor caps")
            })?;
            let score_index = self.score_tensor_index.load(Ordering::Relaxed) as usize;
            let kind = match structure.name().as_str() {
                "other/tensor" => {
                    if score_index != 0 {
                        return Err(gst::loggable_error!(
                            gst::CAT_RUST,
                            "scoregate score-tensor-index must be 0 for a single tensor"
                        ));
                    }
                    let type_name: String = structure
                        .get("type")
                        .unwrap_or_else(|_| "float32".to_string());
                    TensorKind::parse(&type_name).ok_or_else(|| {
                        gst::loggable_error!(
                            gst::CAT_RUST,
                            "scoregate does not support this tensor type"
                        )
                    })?
                }
                "other/tensors" => {
                    let format: String = structure
                        .get("format")
                        .unwrap_or_else(|_| "static".to_string());
                    if !format.eq_ignore_ascii_case("static") {
                        return Err(gst::loggable_error!(
                            gst::CAT_RUST,
                            "scoregate only supports static tensors"
                        ));
                    }
                    let types: String = structure.get("types").map_err(|_| {
                        gst::loggable_error!(
                            gst::CAT_RUST,
                            "scoregate needs concatenated tensor types"
                        )
                    })?;
                    let types: Vec<&str> = types.split(',').map(str::trim).collect();
                    let num_tensors = structure
                        .get::<i32>("num_tensors")
                        .ok()
                        .and_then(|value| usize::try_from(value).ok())
                        .or_else(|| {
                            structure
                                .get::<u32>("num_tensors")
                                .ok()
                                .map(|value| value as usize)
                        })
                        .unwrap_or(types.len());
                    if score_index >= types.len() || score_index >= num_tensors {
                        return Err(gst::loggable_error!(
                            gst::CAT_RUST,
                            "scoregate score-tensor-index is out of range"
                        ));
                    }
                    TensorKind::parse(types[score_index]).ok_or_else(|| {
                        gst::loggable_error!(
                            gst::CAT_RUST,
                            "scoregate does not support this tensor type"
                        )
                    })?
                }
                _ => {
                    return Err(gst::loggable_error!(
                        gst::CAT_RUST,
                        "scoregate needs NNStreamer tensor caps"
                    ))
                }
            };
            {
                let mut runtime = self
                    .runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                runtime.kind = Some(kind);
            }
            self.parent_set_caps(incaps, outcaps)
        }

        fn transform_ip(
            &self,
            buffer: &mut gst::BufferRef,
        ) -> std::result::Result<gst::FlowSuccess, gst::FlowError> {
            let index = self.score_tensor_index.load(Ordering::Relaxed) as usize;
            if index >= buffer.n_memory() {
                return Err(gst::FlowError::Error);
            }
            let kind = {
                let runtime = self
                    .runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                runtime.kind.ok_or(gst::FlowError::NotNegotiated)?
            };
            let threshold = f64::from_bits(self.threshold_bits.load(Ordering::Relaxed)) as f32;
            let memory = buffer.peek_memory(index);
            let value = first_tensor_value(memory, kind).ok_or(gst::FlowError::Error)?;
            if value >= threshold {
                Ok(gst::FlowSuccess::Ok)
            } else {
                self.dropped_frames.fetch_add(1, Ordering::Relaxed);
                Ok(BASE_TRANSFORM_FLOW_DROPPED)
            }
        }
    }
}

glib::wrapper! {
    pub struct ScoreGate(ObjectSubclass<imp::ScoreGate>)
        @extends BaseTransform, gst::Element, gst::Object;
}

impl ScoreGate {
    pub fn new(name: Option<&str>) -> Self {
        glib::Object::builder().property("name", name).build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tensor_kind_parses_supported_names_and_rejects_unknown() {
        assert_eq!(TensorKind::parse("float32"), Some(TensorKind::Float32));
        assert_eq!(TensorKind::parse("float"), Some(TensorKind::Float32));
        assert_eq!(TensorKind::parse("uint8"), Some(TensorKind::Uint8));
        assert_eq!(TensorKind::parse("int8"), Some(TensorKind::Int8));
        assert_eq!(TensorKind::parse("bogus"), None);
    }

    #[test]
    fn first_tensor_value_reads_little_endian_scalars() {
        let _ = gst::init();
        let bytes = 0.75f32.to_ne_bytes().to_vec();
        let memory = gst::Memory::from_slice(bytes);
        assert_eq!(first_tensor_value(&memory, TensorKind::Float32), Some(0.75));
        let bytes = vec![0, 0, 0, 1];
        let memory = gst::Memory::from_slice(bytes);
        assert_eq!(
            first_tensor_value(&memory, TensorKind::Uint32),
            Some(16_777_216.0)
        );
        let memory = gst::Memory::from_slice(Vec::new());
        assert_eq!(first_tensor_value(&memory, TensorKind::Float32), None);
    }
}
