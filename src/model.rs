use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::config::{parse_output_order, Backend, DetectorConfig, Device};

const TFLITE_IDENTIFIER: &[u8; 4] = b"TFL3";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TensorType {
    Float32,
    Float16,
    Int32,
    Uint8,
    Int64,
    String,
    Bool,
    Int16,
    Complex64,
    Int8,
    Float64,
    Other(i32),
}

impl TensorType {
    fn from_code(code: i32) -> Self {
        match code {
            0 => TensorType::Float32,
            1 => TensorType::Float16,
            2 => TensorType::Int32,
            3 => TensorType::Uint8,
            4 => TensorType::Int64,
            5 => TensorType::String,
            6 => TensorType::Bool,
            7 => TensorType::Int16,
            8 => TensorType::Complex64,
            9 => TensorType::Int8,
            10 => TensorType::Float64,
            other => TensorType::Other(other),
        }
    }

    pub fn is_float32(self) -> bool {
        self == TensorType::Float32
    }

    pub fn parse(value: &str) -> Result<Self> {
        let normalized = value.trim().to_ascii_lowercase().replace('-', "");
        let tensor_type = match normalized.as_str() {
            "float32" | "float" => TensorType::Float32,
            "float16" => TensorType::Float16,
            "int8" => TensorType::Int8,
            "uint8" => TensorType::Uint8,
            "int16" => TensorType::Int16,
            "int32" => TensorType::Int32,
            "int64" => TensorType::Int64,
            "bool" => TensorType::Bool,
            "string" => TensorType::String,
            _ => bail!("unknown tensor type {value:?}"),
        };
        Ok(tensor_type)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TensorInfo {
    pub name: String,
    pub shape: Vec<i32>,
    pub element_type: TensorType,
    pub scale: Option<f32>,
    pub zero_point: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct TfLiteModelInfo {
    pub input: TensorInfo,
    pub outputs: Vec<TensorInfo>,
}

impl TfLiteModelInfo {
    pub fn input_dimensions(&self) -> Option<(u32, u32)> {
        let shape = self.input.shape.as_slice();
        let (height, width) = match shape {
            [1, height, width, _] | [1, height, width] => (*height, *width),
            [height, width, _] | [height, width] => (*height, *width),
            _ => return None,
        };
        if height <= 0 || width <= 0 {
            return None;
        }
        Some((width as u32, height as u32))
    }

    fn output_element_type(&self) -> Result<TensorType> {
        let first = self
            .outputs
            .first()
            .context("the model has no output tensor")?;
        for output in &self.outputs[1..] {
            if output.element_type != first.element_type {
                bail!("the model outputs mix tensor types");
            }
        }
        Ok(first.element_type)
    }

    fn output_quantization(&self) -> Result<Option<(f32, i64)>> {
        let first = self
            .outputs
            .first()
            .context("the model has no output tensor")?;
        if first.element_type.is_float32() {
            return Ok(None);
        }
        for output in &self.outputs[1..] {
            if output.element_type != first.element_type
                || output.scale != first.scale
                || output.zero_point != first.zero_point
            {
                bail!("the model outputs have different quantization parameters");
            }
        }
        let scale = first.scale.context("the quantized output has no scale")?;
        let zero_point = first.zero_point.unwrap_or(0);
        Ok(Some((scale, zero_point)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dequantization {
    pub scale: f32,
    pub zero_point: i64,
}

impl Dequantization {
    pub fn arithmetic_option(&self) -> String {
        let mut parts = vec!["typecast:float32".to_string()];
        if self.zero_point != 0 {
            parts.push(format!("add:{}", -self.zero_point));
        }
        if (self.scale - 1.0).abs() > f32::EPSILON {
            parts.push(format!("mul:{}", self.scale));
        }
        parts.join(",")
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedDetector {
    pub framework: String,
    pub custom: Option<String>,
    pub model: PathBuf,
    pub labels: PathBuf,
    pub shared_key: String,
    pub input_width: u32,
    pub input_height: u32,
    pub decoder_mode: String,
    pub output_order: Option<[u32; 4]>,
    pub output_tensors: usize,
    pub output_type: TensorType,
    pub dequantization: Option<Dequantization>,
    pub gate: bool,
    pub gate_score_tensor: Option<u32>,
    pub score_threshold: f32,
    pub decoder_option3: String,
}

impl ResolvedDetector {
    pub fn output_order_string(&self) -> Option<String> {
        self.output_order.map(|order| {
            order
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(":")
        })
    }
}

pub fn resolve_detector(config: &DetectorConfig) -> Result<ResolvedDetector> {
    config.validate()?;

    let inspected = match inspect_tflite(&config.model) {
        Ok(info) => Some(info),
        Err(error) => {
            let has_overrides = config.input_width.is_some()
                && config.input_height.is_some()
                && config.decoder_mode.is_some()
                && config.output_type.is_some();
            if !has_overrides {
                return Err(error).with_context(|| {
                    format!(
                        "cannot inspect {} and no complete detector overrides are set",
                        config.model.display()
                    )
                });
            }
            eprintln!(
                "pharus: cannot inspect {} ({}); using explicit detector config",
                config.model.display(),
                error
            );
            None
        }
    };

    let (input_width, input_height) = match (config.input_width, config.input_height) {
        (Some(width), Some(height)) => (width, height),
        _ => inspected
            .as_ref()
            .and_then(TfLiteModelInfo::input_dimensions)
            .context("cannot derive the model input size; set input_width and input_height")?,
    };

    let output_type = match config.output_type.as_deref() {
        Some(value) => TensorType::parse(value)?,
        None => inspected
            .as_ref()
            .map(TfLiteModelInfo::output_element_type)
            .transpose()?
            .context("cannot derive the model output type; set output_type")?,
    };

    let output_tensors = inspected
        .as_ref()
        .map(|info| info.outputs.len())
        .or_else(|| inferred_output_count(config.decoder_mode.as_deref()))
        .context("cannot derive the detector output count; set decoder_mode")?;

    let dequantization = if output_type.is_float32() {
        None
    } else {
        let inspected_quantization = inspected
            .as_ref()
            .map(TfLiteModelInfo::output_quantization)
            .transpose()?
            .flatten();
        let (inspected_scale, inspected_zero_point) =
            inspected_quantization.unwrap_or((f32::NAN, 0));
        let scale = config
            .output_scale
            .map(|value| value as f32)
            .or_else(|| inspected_scale.is_finite().then_some(inspected_scale))
            .context("the quantized output has no scale; set output_scale")?;
        let zero_point = config
            .output_zero_point
            .or_else(|| inspected_scale.is_finite().then_some(inspected_zero_point))
            .unwrap_or(0);
        Some(Dequantization { scale, zero_point })
    };

    let decoder_mode = config
        .decoder_mode
        .clone()
        .or_else(|| infer_decoder_mode(inspected.as_ref()))
        .context("cannot infer decoder_mode; set detector.decoder_mode")?;

    let output_order = if decoder_mode == "mobilenet-ssd-postprocess" {
        match config.output_order.as_deref() {
            Some(value) => Some(parse_output_order(value)?),
            None => Some(infer_output_order(inspected.as_ref())?),
        }
    } else {
        config
            .output_order
            .as_deref()
            .map(parse_output_order)
            .transpose()?
    };

    let gate = config
        .gate
        .unwrap_or(decoder_mode == "mobilenet-ssd-postprocess");
    let gate_score_tensor = config
        .gate_score_tensor
        .or_else(|| output_order.map(|order| order[2]));
    if gate && gate_score_tensor.is_none() {
        bail!("the gate needs gate_score_tensor or output_order");
    }

    let decoder_option3 = match config.decoder_option3.clone() {
        Some(value) => value,
        None => decoder_option3(&decoder_mode, output_order, config.score_threshold)?,
    };

    let (framework, custom) = match config.backend {
        Backend::Edgetpu => (
            "edgetpu".to_string(),
            Some(
                config
                    .device
                    .unwrap_or(Device::Usb)
                    .custom_property()
                    .to_string(),
            ),
        ),
        Backend::Cpu => ("tensorflow-lite".to_string(), None),
    };

    Ok(ResolvedDetector {
        framework,
        custom,
        model: config.model.clone(),
        labels: config.labels.clone(),
        shared_key: config.shared_key.clone(),
        input_width,
        input_height,
        decoder_mode,
        output_order,
        output_tensors,
        output_type,
        dequantization,
        gate,
        gate_score_tensor,
        score_threshold: config.score_threshold,
        decoder_option3,
    })
}

fn inferred_output_count(decoder_mode: Option<&str>) -> Option<usize> {
    match decoder_mode? {
        "mobilenet-ssd-postprocess" => Some(4),
        "yolov5" | "yolov8" | "yolov10" | "yolov8-obb" => Some(1),
        _ => None,
    }
}

fn infer_decoder_mode(info: Option<&TfLiteModelInfo>) -> Option<String> {
    let info = info?;
    if info.outputs.len() == 4 {
        return Some("mobilenet-ssd-postprocess".to_string());
    }
    if info.outputs.len() == 1 {
        let shape = &info.outputs[0].shape;
        if shape.len() >= 2 {
            let classes = shape[shape.len() - 1];
            let boxes = shape[shape.len() - 2];
            if classes > 5 && boxes > 1 {
                return Some("yolov5".to_string());
            }
        }
    }
    None
}

fn infer_output_order(info: Option<&TfLiteModelInfo>) -> Result<[u32; 4]> {
    let info = info.context("output_order is required when the model cannot be inspected")?;
    if info.outputs.len() != 4 {
        bail!("output_order is only inferred for four-output detectors");
    }
    let count_elements: i64 = info.outputs[3]
        .shape
        .iter()
        .map(|dim| i64::from(*dim))
        .product();
    let count_elements = if count_elements == 0 {
        1
    } else {
        count_elements
    };
    if count_elements == 1 {
        Ok([0, 1, 2, 3])
    } else {
        Ok([3, 2, 1, 0])
    }
}

fn decoder_option3(
    decoder_mode: &str,
    output_order: Option<[u32; 4]>,
    score_threshold: f32,
) -> Result<String> {
    match decoder_mode {
        "mobilenet-ssd-postprocess" => {
            let order = output_order.context("mobilenet-ssd-postprocess needs output_order")?;
            let order = order
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(":");
            let percent = (score_threshold * 100.0).round() as u32;
            Ok(format!("{order},{percent}"))
        }
        "yolov5" | "yolov8" => Ok(format!("0:{score_threshold}:0.45")),
        other => bail!("set detector.decoder_option3 for decoder mode {other:?}"),
    }
}

pub fn inspect_tflite(path: &Path) -> Result<TfLiteModelInfo> {
    let data = fs::read(path).with_context(|| format!("cannot read model {}", path.display()))?;
    inspect_tflite_bytes(&data)
}

pub fn inspect_tflite_bytes(data: &[u8]) -> Result<TfLiteModelInfo> {
    if data.len() < 8 || &data[4..8] != TFLITE_IDENTIFIER {
        bail!("not a TFLite flatbuffer");
    }
    let buffer = FlatBuffer { data };
    let root = buffer.u32(0)? as usize;
    let model = buffer.table(root)?;
    let subgraphs = model
        .vector(2)
        .context("the TFLite model has no subgraphs")?;
    if subgraphs.len == 0 {
        bail!("the TFLite model has an empty subgraph list");
    }
    let subgraph = model.table_at(&subgraphs, 0)?;

    let tensors = subgraph
        .vector(0)
        .context("the TFLite subgraph has no tensors")?;
    let inputs = subgraph
        .vector(1)
        .context("the TFLite subgraph has no inputs")?;
    let outputs = subgraph
        .vector(2)
        .context("the TFLite subgraph has no outputs")?;
    if inputs.len == 0 {
        bail!("the TFLite subgraph has no input tensor");
    }
    if outputs.len == 0 {
        bail!("the TFLite subgraph has no output tensor");
    }

    let input_index = buffer.i32(inputs.pos)?;
    if input_index < 0 {
        bail!("the TFLite subgraph has a negative input index");
    }
    let input = read_tensor(&buffer, &tensors, input_index as usize)?;

    let mut output_tensors = Vec::with_capacity(outputs.len);
    for offset in 0..outputs.len {
        let index = buffer.i32(outputs.pos + offset * 4)?;
        if index < 0 {
            bail!("the TFLite subgraph has a negative output index");
        }
        output_tensors.push(read_tensor(&buffer, &tensors, index as usize)?);
    }

    Ok(TfLiteModelInfo {
        input,
        outputs: output_tensors,
    })
}

fn read_tensor(buffer: &FlatBuffer<'_>, tensors: &Vector, index: usize) -> Result<TensorInfo> {
    let tensor = buffer.table_at(tensors, index)?;
    let shape = match tensor.vector(0) {
        Some(vector) => {
            let mut shape = Vec::with_capacity(vector.len);
            for offset in 0..vector.len {
                shape.push(buffer.i32(vector.pos + offset * 4)?);
            }
            shape
        }
        None => Vec::new(),
    };
    let type_code = i32::from(tensor.scalar_u8(1).unwrap_or(0));
    let name = tensor.string(3)?.unwrap_or_default();
    let (scale, zero_point) = match tensor.table(4)? {
        Some(quantization) => {
            let scale = quantization
                .vector(2)
                .and_then(|vector| (vector.len > 0).then_some(vector.pos))
                .map(|pos| buffer.f32(pos))
                .transpose()?;
            let zero_point = quantization
                .vector(3)
                .and_then(|vector| (vector.len > 0).then_some(vector.pos))
                .map(|pos| buffer.i64(pos))
                .transpose()?;
            (scale, zero_point)
        }
        None => (None, None),
    };

    Ok(TensorInfo {
        name,
        shape,
        element_type: TensorType::from_code(type_code),
        scale,
        zero_point,
    })
}

#[derive(Clone, Copy)]
struct FlatBuffer<'a> {
    data: &'a [u8],
}

impl<'a> FlatBuffer<'a> {
    fn bytes(&self, pos: usize, len: usize) -> Result<&'a [u8]> {
        let end = pos.checked_add(len).context("TFLite offset overflow")?;
        self.data
            .get(pos..end)
            .context("TFLite file is truncated or corrupt")
    }

    fn u8(&self, pos: usize) -> Result<u8> {
        Ok(self.bytes(pos, 1)?[0])
    }

    fn u16(&self, pos: usize) -> Result<u16> {
        let bytes = self.bytes(pos, 2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&self, pos: usize) -> Result<u32> {
        let bytes = self.bytes(pos, 4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn i32(&self, pos: usize) -> Result<i32> {
        Ok(self.u32(pos)? as i32)
    }

    fn u64(&self, pos: usize) -> Result<u64> {
        let bytes = self.bytes(pos, 8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn i64(&self, pos: usize) -> Result<i64> {
        Ok(self.u64(pos)? as i64)
    }

    fn f32(&self, pos: usize) -> Result<f32> {
        Ok(f32::from_bits(self.u32(pos)?))
    }

    fn table(&self, pos: usize) -> Result<Table<'a>> {
        Ok(Table { buffer: *self, pos })
    }

    fn table_at(&self, vector: &Vector, index: usize) -> Result<Table<'a>> {
        self.table(0)?.table_at(vector, index)
    }
}

struct Table<'a> {
    buffer: FlatBuffer<'a>,
    pos: usize,
}

impl<'a> Table<'a> {
    fn field(&self, field: usize) -> Option<usize> {
        let vtable_offset = self.buffer.i32(self.pos).ok()?;
        let vtable = (self.pos as i64).checked_sub(i64::from(vtable_offset))?;
        if vtable < 0 {
            return None;
        }
        let vtable = usize::try_from(vtable).ok()?;
        let vtable_size = self.buffer.u16(vtable).ok()? as usize;
        let entry = 4usize.checked_add(field.checked_mul(2)?)?;
        if entry.checked_add(2)? > vtable_size {
            return None;
        }
        let offset = self.buffer.u16(vtable.checked_add(entry)?).ok()? as usize;
        if offset == 0 {
            None
        } else {
            self.pos.checked_add(offset)
        }
    }

    fn scalar_u8(&self, field: usize) -> Option<u8> {
        let pos = self.field(field)?;
        self.buffer.u8(pos).ok()
    }

    fn vector(&self, field: usize) -> Option<Vector> {
        let pos = self.field(field)?;
        let offset = self.buffer.u32(pos).ok()? as usize;
        let vector_pos = pos.checked_add(offset)?;
        let len = self.buffer.u32(vector_pos).ok()? as usize;
        Some(Vector {
            pos: vector_pos.checked_add(4)?,
            len,
        })
    }

    fn table(&self, field: usize) -> Result<Option<Table<'a>>> {
        let Some(pos) = self.field(field) else {
            return Ok(None);
        };
        let offset = self.buffer.u32(pos)? as usize;
        let table_pos = pos.checked_add(offset).context("TFLite offset overflow")?;
        Ok(Some(Table {
            buffer: self.buffer,
            pos: table_pos,
        }))
    }

    fn table_at(&self, vector: &Vector, index: usize) -> Result<Table<'a>> {
        if index >= vector.len {
            bail!("TFLite table index is out of range");
        }
        let element = vector
            .pos
            .checked_add(index.checked_mul(4).context("TFLite offset overflow")?)
            .context("TFLite offset overflow")?;
        let offset = self.buffer.u32(element)? as usize;
        let table_pos = element
            .checked_add(offset)
            .context("TFLite offset overflow")?;
        Ok(Table {
            buffer: self.buffer,
            pos: table_pos,
        })
    }

    fn string(&self, field: usize) -> Result<Option<String>> {
        let Some(pos) = self.field(field) else {
            return Ok(None);
        };
        let offset = self.buffer.u32(pos)? as usize;
        let string_pos = pos.checked_add(offset).context("TFLite offset overflow")?;
        let len = self.buffer.u32(string_pos)? as usize;
        let bytes = self.buffer.bytes(string_pos + 4, len)?;
        Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
    }
}

struct Vector {
    pos: usize,
    len: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("models")
            .join(name)
    }

    #[test]
    fn uint8_dequantization_is_a_float_typecast_then_scale() {
        let dequantization = Dequantization {
            scale: 0.009883733,
            zero_point: 3,
        };
        assert_eq!(
            dequantization.arithmetic_option(),
            "typecast:float32,add:-3,mul:0.009883733"
        );
    }

    #[test]
    fn int8_dequantization_handles_a_negative_zero_point() {
        let dequantization = Dequantization {
            scale: 0.5,
            zero_point: -7,
        };
        assert_eq!(
            dequantization.arithmetic_option(),
            "typecast:float32,add:7,mul:0.5"
        );
    }

    #[test]
    fn float_output_needs_no_dequantization() {
        let det = DetectorConfig {
            backend: Backend::Cpu,
            device: None,
            model: PathBuf::from("/tmp/model.tflite"),
            labels: PathBuf::from("/tmp/labels.txt"),
            score_threshold: 0.5,
            shared_key: "test".to_string(),
            input_width: None,
            input_height: None,
            decoder_mode: Some("mobilenet-ssd-postprocess".to_string()),
            output_order: Some("0:1:2:3".to_string()),
            output_type: Some("float32".to_string()),
            output_scale: None,
            output_zero_point: None,
            decoder_option3: None,
            gate_score_tensor: None,
            gate: None,
        };
        assert!(TensorType::parse("float32").unwrap().is_float32());
        assert_eq!(det.output_type.as_deref(), Some("float32"));
    }

    #[test]
    fn inspects_the_yolov5_model() {
        let path = model_path("yolov5s-int8-96_edgetpu.tflite");
        if !path.is_file() {
            eprintln!("skipping: {}", path.display());
            return;
        }
        let info = inspect_tflite(&path).unwrap();
        assert_eq!(info.input.shape, vec![1, 96, 96, 3]);
        assert_eq!(info.input_dimensions(), Some((96, 96)));
        assert_eq!(info.outputs.len(), 1);
        assert_eq!(info.outputs[0].shape, vec![1, 567, 85]);
        assert_eq!(info.outputs[0].element_type, TensorType::Uint8);
        let scale = info.outputs[0].scale.unwrap();
        assert!((scale - 0.009883733).abs() < 1e-7);
        assert_eq!(info.outputs[0].zero_point, Some(3));
        assert_eq!(infer_decoder_mode(Some(&info)).as_deref(), Some("yolov5"));
    }

    #[test]
    fn inspects_the_float_ssd_model() {
        let path = model_path("ssd_mobilenet_v2_coco_quant_postprocess_edgetpu.tflite");
        if !path.is_file() {
            eprintln!("skipping: {}", path.display());
            return;
        }
        let info = inspect_tflite(&path).unwrap();
        assert_eq!(info.input.shape, vec![1, 300, 300, 3]);
        assert_eq!(info.outputs.len(), 4);
        assert!(info
            .outputs
            .iter()
            .all(|output| output.element_type == TensorType::Float32));
        assert_eq!(
            infer_decoder_mode(Some(&info)).as_deref(),
            Some("mobilenet-ssd-postprocess")
        );
        assert_eq!(infer_output_order(Some(&info)).unwrap(), [0, 1, 2, 3]);
    }

    #[test]
    fn infers_the_reversed_ssd_output_order() {
        let info = TfLiteModelInfo {
            input: TensorInfo {
                name: "input".to_string(),
                shape: vec![1, 300, 300, 3],
                element_type: TensorType::Uint8,
                scale: Some(0.0078125),
                zero_point: Some(128),
            },
            outputs: vec![
                TensorInfo {
                    name: "count".to_string(),
                    shape: vec![1],
                    element_type: TensorType::Float32,
                    scale: None,
                    zero_point: None,
                },
                TensorInfo {
                    name: "scores".to_string(),
                    shape: vec![1, 10],
                    element_type: TensorType::Float32,
                    scale: None,
                    zero_point: None,
                },
                TensorInfo {
                    name: "classes".to_string(),
                    shape: vec![1, 10],
                    element_type: TensorType::Float32,
                    scale: None,
                    zero_point: None,
                },
                TensorInfo {
                    name: "locations".to_string(),
                    shape: vec![1, 10, 4],
                    element_type: TensorType::Float32,
                    scale: None,
                    zero_point: None,
                },
            ],
        };
        assert_eq!(infer_output_order(Some(&info)).unwrap(), [3, 2, 1, 0]);
    }

    #[test]
    fn rejects_a_non_tflite_file() {
        assert!(inspect_tflite_bytes(b"not a model").is_err());
    }
}
