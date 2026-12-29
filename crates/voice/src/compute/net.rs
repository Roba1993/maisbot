//! Computes the networks of the recognition with tract, on the graphics unit.

use super::{
    platform::{self, File},
    weights,
};
use tract_gpu::tensor::DeviceTensorExt;
use tract_onnx::prelude::*;
use tract_onnx::tract_core::ops::konst::Const;
use tract_onnx::tract_core::runtime::{Runnable, runtime_for_name};

/// Where a network computes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Device {
    Graphics,
    Processor,
}

impl Device {
    /// The name of tract's runtime.
    fn runtime(self) -> &'static str {
        match self {
            Self::Graphics => "wgpu",
            Self::Processor => "default",
        }
    }
}

/// Prepares the graphics unit. Fails if there is none.
pub(super) async fn prepare() -> Result<(), String> {
    let context = tract_wgpu::wgpu_context_async().await;
    context.map(drop).map_err(text)
}

/// A loaded network.
pub(super) struct Net(Box<dyn Runnable>);

impl Net {
    /// Loads a network.
    pub(super) async fn load([graph, weights]: [&File; 2], device: Device) -> Result<Self, String> {
        let graph = platform::bytes(graph).await?;
        let net = weights::with_file(weights, || Self::build(&graph, device));
        net.map(Self).map_err(text)
    }

    /// Turns a file into a network.
    fn build(graph: &[u8], device: Device) -> TractResult<Box<dyn Runnable>> {
        let mut onnx = tract_onnx::onnx()
            .with_ignore_output_shapes(true)
            .with_ignore_output_types(true)
            .with_ignore_value_info(true)
            .with_lazy_external_data(true);
        onnx.op_register.insert("MatMulNBits", weights::product);
        let proto = onnx.proto_model_for_read(&mut &*graph)?;
        let mut model = onnx.parse(&proto, None)?.model;
        weights::connect(&mut model, &proto)?;
        drop(proto);
        let mut model = model.into_typed()?;
        unpack_weights(&mut model)?;
        let runtime = runtime_for_name(device.runtime())?;
        let runtime = runtime.ok_or_else(|| TractError::msg("tract lacks a runtime"))?;
        let model = model.into_decluttered()?;
        runtime.prepare(model)
    }

    /// Computes the outputs. Those of the graphics unit stay there, to be used as inputs again
    /// without copying them back and forth.
    pub(super) fn run<const IN: usize, const OUT: usize>(&self, inputs: [TValue; IN]) -> Result<[TValue; OUT], String> {
        let outputs = self.0.run(inputs.into_iter().collect()).map_err(text)?;
        let outputs: Vec<_> = outputs.into_iter().collect();
        let error = |outputs: Vec<_>| format!("the network has {} outputs", outputs.len());
        outputs.try_into().map_err(error)
    }
}

/// Computes everything that depends on no input. tract leaves out what takes more memory
/// afterwards, and would unpack the weights again in every run.
fn unpack_weights(model: &mut TypedModel) -> TractResult<()> {
    for id in model.eval_order()? {
        let facts = model.node_input_facts(id)?.into_iter();
        let inputs = facts.map(|fact| Some(fact.konst.clone()?.into_tvalue()));
        let inputs: Option<TVec<_>> = inputs.collect();
        let Some(inputs) = inputs.filter(|inputs| !inputs.is_empty()) else {
            continue;
        };
        let Some(outputs) = model.node(id).op.eval_out_of_plan(inputs)? else {
            continue;
        };
        if let [output] = outputs.as_slice() {
            let output = output.clone().into_arc_tensor();
            for input in std::mem::take(&mut model.nodes[id].inputs) {
                let successors = &mut model.nodes[input.node].outputs[input.slot].successors;
                successors.retain(|successor| successor.node != id);
            }
            model.nodes[id].outputs[0].fact = TypedFact::try_from(output.clone())?;
            model.nodes[id].op = Box::new(Const::new(output)?);
        }
    }
    Ok(())
}

/// A tensor of numbers.
pub(super) fn floats(values: &[f32], dims: &[usize]) -> Result<TValue, String> {
    let tensor = Tensor::from_shape(dims, values).map_err(text)?;
    Ok(tensor.into_tvalue())
}

/// A tensor with a single whole number.
pub(super) fn int(value: i64, dims: &[usize]) -> Result<TValue, String> {
    let tensor = Tensor::from_shape(dims, &[value]).map_err(text)?;
    Ok(tensor.into_tvalue())
}

/// The first whole number of an output, which tract may keep as a symbolic size.
pub(super) fn whole(tensor: &Tensor) -> Result<i64, String> {
    tensor.cast_to_scalar::<i64>().map_err(text)
}

/// The numbers of an output from the processor.
pub(super) fn slice(tensor: &Tensor) -> Result<&[f32], String> {
    let values = tensor.try_as_plain_ram().map_err(text)?;
    values.as_slice::<f32>().map_err(text)
}

/// Copies the numbers of an output from the graphics unit.
pub(super) async fn download(tensor: &Tensor) -> Result<Vec<f32>, String> {
    let Some(on_gpu) = tensor.as_device_tensor() else {
        return Ok(slice(tensor)?.to_vec());
    };
    let copied = tract_wgpu::to_host_async(on_gpu).await.map_err(text)?;
    Ok(slice(&copied)?.to_vec())
}

/// A readable text for an error from tract, with its causes.
fn text(error: TractError) -> String {
    format!("{error:#}")
}
