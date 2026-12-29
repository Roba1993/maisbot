//! Hands the weights of a network to tract, without ever holding the whole file in memory.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use super::platform::File;
use tract_gpu::tensor::IntoDevice;
use tract_onnx::model::ParsingContext;
use tract_onnx::pb::{ModelProto, NodeProto};
use tract_onnx::prelude::*;
use tract_onnx::tract_core::ops::einsum::EinSum;
use tract_onnx::tract_core::ops::konst::Const;
use tract_onnx::tract_hir::internal::*;
use tract_onnx::tract_hir::tract_core::tract_data::prelude::Blob as Bytes;
use tract_onnx::tract_hir::tract_core::tract_linalg::block_quant::{BlockQuant, BlockQuantFact, BlockQuantStorage, Q4_0};

/// Weights that share a scale.
const BLOCK: usize = 32;
/// Bytes per block in the file, two weights each.
const PACKED: usize = BLOCK / 2;

thread_local! {
    /// The file of the network that is being loaded. tract wants to share its weights between
    /// threads, which a browser's `Blob` does not allow.
    static FILE: RefCell<Option<File>> = const { RefCell::new(None) };
}

/// Runs `load` with this file of weights.
pub(super) fn with_file<T>(file: &File, load: impl FnOnce() -> T) -> T {
    FILE.set(Some(file.clone()));
    let result = load();
    FILE.set(None);
    result
}

/// Where in the file each weight is: its first byte and the one after its last.
#[derive(Debug)]
struct Places(HashMap<String, (usize, usize)>);

impl Places {
    /// Reads the places from a network.
    fn new(proto: &ModelProto) -> Self {
        let tensors = proto.graph.iter().flat_map(|graph| &graph.initializer);
        let places = tensors.filter_map(|tensor| {
            let value = |key: &str| -> Option<usize> {
                let entry = tensor.external_data.iter().find(|entry| entry.key == key)?;
                entry.value.parse().ok()
            };
            let start = value("offset")?;
            Some((tensor.name.clone(), (start, start + value("length")?)))
        });
        Self(places.collect())
    }
}

impl WeightSource for Places {
    fn load(&self, name: &str, dt: DatumType, shape: &[usize]) -> TractResult<Tensor> {
        let (start, end) = self.0.get(name).context("not in the file")?;
        let mut tensor = Tensor::zero_dt(dt, shape)?;
        let target = tensor.as_bytes_mut();
        ensure!(end - start == target.len(), "wrong size");
        let read = FILE.with_borrow(|file| file.as_ref().ok_or("there is no file")?.read(*start, target));
        read.map_err(TractError::msg)?;
        Ok(tensor)
    }
}

/// Connects the weights of a network with the file. The 4 bit ones, by far the most, are only read
/// when they are needed.
pub(super) fn connect(model: &mut InferenceModel, proto: &ModelProto) -> TractResult<()> {
    let places = Arc::new(Places::new(proto));
    for node in &mut model.nodes {
        let value = node.op_as::<Const>().map(Const::val);
        let Some(named) = value.and_then(|value| value.storage_as::<NamedStorage>()) else {
            continue;
        };
        let weight = named.with_source(places.clone());
        let mut weight = weight.into_tensor();
        if weight.datum_type() != DatumType::U8 {
            weight = weight.into_plain_ram()?;
        }
        node.op = Box::new(Const::new(weight.into_arc_tensor())?);
        node.outputs[0].fact = InferenceFact::default();
    }
    Ok(())
}

/// Builds the product with a matrix of 4 bit weights. tract's own way gives the same result, but
/// takes seconds for all of them and holds every weight twice.
pub(super) fn product(context: &ParsingContext, node: &NodeProto) -> TractResult<(Box<dyn InferenceOp>, Vec<String>)> {
    let bits: usize = node.get_attr("bits")?;
    let block: usize = node.get_attr("block_size")?;
    // A few matrices have weights around a value other than zero.
    if node.input.len() != 3 || bits != 4 || block != BLOCK {
        let register = tract_onnx::onnx().op_register;
        let tracts = register.0.get("MatMulNBits").context("tract lacks it")?;
        return tracts(context, node);
    }
    let (inputs, outputs) = (node.get_attr("K")?, node.get_attr("N")?);
    Ok((expand(Product { inputs, outputs }), Vec::new()))
}

/// The product with a matrix of 4 bit weights around zero.
#[derive(Debug, Clone)]
struct Product {
    inputs: usize,
    outputs: usize,
}

impl Expansion for Product {
    fn name(&self) -> StaticName {
        "Product".into()
    }

    fn rules<'r, 'p: 'r, 's: 'r>(
        &'s self,
        solver: &mut Solver<'r>,
        inputs: &'p [TensorProxy],
        outputs: &'p [TensorProxy],
    ) -> InferenceResult {
        solver.equals(&outputs[0].datum_type, &inputs[0].datum_type)?;
        solver.equals(&outputs[0].rank, &inputs[0].rank)?;
        solver.given(&inputs[0].rank, move |solver, rank| {
            let last = rank as usize - 1;
            for axis in 0..last {
                solver.equals(&outputs[0].shape[axis], &inputs[0].shape[axis])?;
            }
            solver.equals(&outputs[0].shape[last], self.outputs.to_dim())
        })
    }

    fn wire(&self, prefix: &str, model: &mut TypedModel, inputs: &[OutletId]) -> TractResult<TVec<OutletId>> {
        let constant = |outlet| -> TractResult<Arc<Tensor>> {
            let value = model.outlet_fact(outlet)?.konst.clone();
            value.context("the weights are not constant")
        };
        let (weights, scales) = (constant(inputs[1])?, constant(inputs[2])?);
        // The original would keep the numbers after reading them.
        let weights = Tensor::clone(&weights);
        let scales = scales.cast_to::<f16>()?;
        let packed = pack(weights.try_as_plain_ram()?.as_slice()?, scales.try_as_plain_ram()?.as_slice()?)?;
        let format = Box::new(Q4_0);
        let shape = [1, self.outputs, self.inputs];
        let fact = BlockQuantFact::new(format.clone(), shape.as_slice().into());
        let storage = BlockQuantStorage::new(format, shape[1], shape[2], Arc::new(packed))?;
        let tensor = storage.into_tensor_with_shape(f32::datum_type(), &shape);
        // Goes to the graphics unit at once, so that only one matrix at a time takes memory here.
        // The fact still describes the weights, by which tract chooses how to compute.
        let tensor = tensor.into_device()?.into_tensor();
        let matrix = Const::new_with_exotic_fact(Arc::new(tensor), Box::new(fact))?;
        let matrix = model.wire_node(format!("{prefix}.weights"), matrix, &[])?[0];

        let axes: String = ('a'..).take(model.outlet_fact(inputs[0])?.rank() - 1).collect();
        let axes = AxesMapping::from_strs(&[format!("{axes}k"), "gnk".to_string()], &[format!("{axes}n")])?;
        let product = EinSum::new(axes, f32::datum_type());
        model.wire_node(prefix, product, &[inputs[0], matrix])
    }
}

/// Puts the weights in tract's order: every block begins with its scale, and each byte holds a
/// weight from the first and one from the second half.
fn pack(weights: &[u8], scales: &[f16]) -> TractResult<Bytes> {
    ensure!(weights.len() == scales.len() * PACKED, "wrong number of scales");
    let size = Q4_0.block_bytes();
    let mut packed = vec![0; scales.len() * size];
    let (blocks, _) = weights.as_chunks::<PACKED>();
    for ((target, block), scale) in packed.chunks_exact_mut(size).zip(blocks).zip(scales) {
        let (start, target) = target.split_at_mut(2);
        start.copy_from_slice(&scale.to_le_bytes());
        let (first, second) = block.split_at(PACKED / 2);
        for ((pair, a), b) in target.as_chunks_mut::<2>().0.iter_mut().zip(first).zip(second) {
            *pair = [a & 15 | b << 4, a >> 4 | b & 240];
        }
    }
    Bytes::from_bytes_alignment(&packed, 128)
}
