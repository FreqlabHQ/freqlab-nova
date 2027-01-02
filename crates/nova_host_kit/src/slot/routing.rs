//! The slot's buses and channel matrices: the layouts asked of the hosted plugin, and the
//! user's matrices or the default mix between its buses and the slot's, kept across new
//! builds and bus changes where their channels still exist.

use nova_plugin_host::{PortRequest, PortShape};

use super::{Current, Slot, SlotError, channels};
use crate::diagnostics::Level;
use crate::matrix::{ChannelMatrix, MatrixError};

/// Input and output buses, main first.
pub(super) type Buses = (Vec<PortShape>, Vec<PortShape>);

impl Slot {
    /// Changes the slot's buses (inactive only). The hosted plugin is asked for the new
    /// layouts, and the user's matrix edits stay where their bus and channel still exist.
    ///
    /// # Errors
    ///
    /// [`SlotError::Active`] while the host has the slot running: hosts read a plugin's
    /// buses while it is inactive.
    pub fn set_buses(
        &mut self,
        inputs: Vec<PortShape>,
        outputs: Vec<PortShape>,
    ) -> Result<(), SlotError> {
        if self.active.is_some() {
            return Err(SlotError::Active);
        }
        if inputs == self.config.inputs && outputs == self.config.outputs {
            return Ok(());
        }
        let old_rack = (
            std::mem::replace(&mut self.config.inputs, inputs),
            std::mem::replace(&mut self.config.outputs, outputs),
        );
        let Some(mut current) = self.current.take() else {
            self.fit_matrices(None, (&[], &[]));
            return Ok(());
        };
        let old_plugin = (current.inputs.clone(), current.outputs.clone());
        self.configure_plugin(&mut current);
        self.fit_matrices(
            Some((old_rack, old_plugin)),
            (&current.inputs, &current.outputs),
        );
        self.current = Some(current);
        Ok(())
    }

    /// Asks the (inactive) plugin for the slot's layouts on the buses both have, bus `n`
    /// for bus `n`, then reads back what it has: all of them, else the main buses alone,
    /// else none, and the matrices bridge the difference.
    pub(super) fn configure_plugin(&mut self, current: &mut Current) {
        let shapes = current.plugin.port_shapes();
        let requests = |main_only: bool| -> Vec<PortRequest> {
            let side = |is_input: bool, rack: &[PortShape], plugin: &[PortShape]| {
                rack.iter()
                    .zip(plugin)
                    .enumerate()
                    .filter(|&(index, (rack, plugin))| (!main_only || index == 0) && rack != plugin)
                    .map(|(index, (rack, _))| PortRequest {
                        is_input,
                        port_index: index as u32,
                        channels: rack.channels,
                        layout: rack.layout.clone(),
                    })
                    .collect::<Vec<_>>()
            };
            let mut requests = side(true, &self.config.inputs, &shapes.inputs);
            requests.extend(side(false, &self.config.outputs, &shapes.outputs));
            requests
        };
        let mut tried: Option<Vec<PortRequest>> = None;
        for main_only in [false, true] {
            let wanted = requests(main_only);
            if wanted.is_empty() || tried.as_ref() == Some(&wanted) {
                break;
            }
            match current.plugin.configure_ports(&wanted) {
                Ok(()) => break,
                Err(error) => self.log.push(
                    Level::Info,
                    format!(
                        "{} kept its layout on {}: {error}",
                        current.plugin.name(),
                        if main_only {
                            "its main buses"
                        } else {
                            "some buses"
                        }
                    ),
                ),
            }
            tried = Some(wanted);
        }
        let shapes = current.plugin.port_shapes();
        if !shapes.inputs.is_empty() || !shapes.outputs.is_empty() {
            current.inputs = shapes.inputs;
            current.outputs = shapes.outputs;
        }
    }

    /// The input and output matrices in use: the user's, or the defaults for the plugin's
    /// buses (`None` without a plugin, or for the input of a plugin with no inputs).
    pub fn matrices(&self) -> (Option<ChannelMatrix>, Option<ChannelMatrix>) {
        (self.input_matrix(), self.output_matrix())
    }
    /// The matrices the user set (`None`: the default mix), for the host's state.
    pub fn user_matrices(&self) -> (Option<&ChannelMatrix>, Option<&ChannelMatrix>) {
        (self.input_matrix.as_ref(), self.output_matrix.as_ref())
    }
    /// The matrix in front of the plugin: the user's, or the default for its buses.
    pub fn input_matrix(&self) -> Option<ChannelMatrix> {
        let current = self.current.as_ref()?;
        if current.inputs.is_empty() {
            return None;
        }
        self.input_matrix
            .clone()
            .or_else(|| ChannelMatrix::for_shapes(&self.config.inputs, &current.inputs).ok())
    }
    /// The matrix after the plugin: the user's, or the default for its buses.
    pub fn output_matrix(&self) -> Option<ChannelMatrix> {
        let current = self.current.as_ref()?;
        self.output_matrix
            .clone()
            .or_else(|| ChannelMatrix::for_shapes(&current.outputs, &self.config.outputs).ok())
    }
    /// Sets (or with `None` resets to the default) a matrix; it must match the plugin's
    /// and the slot's channel counts. Applied with a glide while running.
    ///
    /// # Errors
    ///
    /// - [`SlotError::NoPlugin`]: a matrix was given and no plugin is hosted.
    /// - [`SlotError::Matrix`]: the matrix's shape isn't the plugin's and the slot's
    ///   channel counts.
    pub fn set_matrix(
        &mut self,
        input: bool,
        matrix: Option<ChannelMatrix>,
    ) -> Result<(), SlotError> {
        if let Some(matrix) = &matrix {
            let current = self.current.as_ref().ok_or(SlotError::NoPlugin)?;
            let expected = if input {
                (self.config.input_channels(), channels(&current.inputs))
            } else {
                (channels(&current.outputs), self.config.output_channels())
            };
            if (matrix.inputs() as u32, matrix.outputs() as u32) != expected {
                return Err(SlotError::Matrix(MatrixError::Shape {
                    expected: (expected.0 as usize, expected.1 as usize),
                    got: (matrix.inputs(), matrix.outputs()),
                }));
            }
        }
        if input {
            self.input_matrix = matrix;
        } else {
            self.output_matrix = matrix;
        }
        let applied = if input {
            self.input_matrix()
        } else {
            self.output_matrix()
        };
        let handle = self
            .active
            .as_ref()
            .and_then(|active| active.chain.as_ref())
            .and_then(|chain| {
                if input {
                    chain.input.as_ref()
                } else {
                    chain.output.as_ref()
                }
            });
        if let (Some(handle), Some(matrix)) = (handle, applied) {
            handle.set(&matrix)?;
        }
        Ok(())
    }
    /// Restores matrices from a saved state without checking them against a plugin that
    /// isn't loaded yet; a load drops those that don't fit it.
    pub fn restore_matrices(
        &mut self,
        input: Option<ChannelMatrix>,
        output: Option<ChannelMatrix>,
    ) {
        self.input_matrix = input.and_then(|m| m.validated().ok());
        self.output_matrix = output.and_then(|m| m.validated().ok());
    }
    /// Keeps the user's matrices that fit the buses now: the slot's, and `plugin`'s. With
    /// the buses they were made for (`old`: the slot's, then the plugin's), the edits
    /// whose bus and channel still exist carry over (a new build, a bus change); without,
    /// a matrix that no longer fits is dropped (another plugin).
    pub(super) fn fit_matrices(
        &mut self,
        old: Option<(Buses, Buses)>,
        plugin: (&[PortShape], &[PortShape]),
    ) {
        let (rack_in, rack_out) = (self.config.inputs.clone(), self.config.outputs.clone());
        let fit = |matrix: &mut Option<ChannelMatrix>,
                   from: Option<(&[PortShape], &[PortShape])>,
                   to: (&[PortShape], &[PortShape])| {
            let Some(user) = matrix.as_ref() else {
                return;
            };
            let shape = (channels(to.0) as usize, channels(to.1) as usize);
            if from.is_none() && (user.inputs(), user.outputs()) == shape {
                return;
            }
            *matrix = from.and_then(|from| user.carry_edits(from, to).ok().flatten());
        };
        let old = old.as_ref();
        fit(
            &mut self.input_matrix,
            old.map(|(rack, plugin)| (rack.0.as_slice(), plugin.0.as_slice())),
            (&rack_in, plugin.0),
        );
        fit(
            &mut self.output_matrix,
            old.map(|(rack, plugin)| (plugin.1.as_slice(), rack.1.as_slice())),
            (plugin.1, &rack_out),
        );
    }
    /// Sends the matrices in use to the running chain's matrix nodes.
    pub(super) fn push_matrices(&mut self) {
        let Some(chain) = self.active.as_ref().and_then(|a| a.chain.as_ref()) else {
            return;
        };
        let input = chain
            .input
            .as_ref()
            .and_then(|handle| self.input_matrix_now(handle.shape()));
        let output = self.output_matrix();
        for (handle, matrix) in [(&chain.input, input), (&chain.output, output)] {
            if let (Some(handle), Some(matrix)) = (handle, matrix)
                && handle.shape() == (matrix.inputs(), matrix.outputs())
                && let Err(error) = handle.set(&matrix)
            {
                log::debug!("host kit: a matrix didn't apply: {error}");
            }
        }
    }
}
