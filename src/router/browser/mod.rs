use super::*;
use js_sys::{Array, Float32Array, Function};
use std::cell::RefCell;
use std::num::NonZeroU32;
use std::rc::Rc;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/src/router/browser/browser.js")]
extern "C" {
    #[wasm_bindgen(js_name = canSwitch)]
    fn can_switch() -> bool;
    #[wasm_bindgen(js_name = canPrompt)]
    fn can_prompt() -> bool;
    #[wasm_bindgen(catch)]
    async fn outputs() -> Result<Array, JsValue>;
    #[wasm_bindgen(catch, js_name = promptOutput)]
    async fn prompt_output() -> Result<Device, JsValue>;

    type Device;
    #[wasm_bindgen(method, getter, js_name = deviceId, structural)]
    fn device_id(this: &Device) -> String;
    #[wasm_bindgen(method, getter, structural)]
    fn label(this: &Device) -> String;

    #[wasm_bindgen(catch, js_name = channelLimit)]
    async fn channel_limit(id: &str, rate: u32) -> Result<JsValue, JsValue>;

    type Sink;
    #[wasm_bindgen(constructor, catch)]
    fn new(rate: u32) -> Result<Sink, JsValue>;
    #[wasm_bindgen(method, catch)]
    async fn prepare(
        this: &Sink,
        id: &str,
        channels: u16,
        processor: &str,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    fn connect(this: &Sink, render: &Function, report: &Function) -> Result<(), JsValue>;
    #[wasm_bindgen(method)]
    fn close(this: &Sink);
}

fn backend(error: JsValue) -> OutputError {
    OutputError::Backend(format!("{error:?}"))
}

struct Stream {
    sink: Sink,
    render: Closure<dyn FnMut() -> Float32Array>,
    report: Closure<dyn FnMut(bool)>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.sink.close();
    }
}

pub struct Router<S> {
    ids: Vec<String>,
    plan: Option<OutputPlan>,
    stream: Option<Stream>,
    source: Rc<RefCell<Option<S>>>,
    report: Rc<RefCell<Report>>,
    maximum: Option<u16>,
}

impl<S> Default for Router<S> {
    fn default() -> Self {
        Self {
            ids: vec![String::new()],
            plan: None,
            stream: None,
            source: Rc::default(),
            report: Rc::default(),
            maximum: None,
        }
    }
}

impl<S> Router<S> {
    pub const DEFAULT_INTERFACE: InterfaceId = InterfaceId(0);

    pub fn new() -> Self {
        Self::default()
    }

    pub fn supports_output_selection() -> bool {
        can_switch()
    }

    pub fn supports_output_picker() -> bool {
        can_prompt()
    }

    pub fn interface_for_sink(&mut self, key: &str) -> InterfaceId {
        if key.is_empty() || key == "default" {
            return Self::DEFAULT_INTERFACE;
        }
        let index = self.ids.iter().position(|id| id == key).unwrap_or_else(|| {
            self.ids.push(key.to_owned());
            self.ids.len() - 1
        });
        InterfaceId(index as u64)
    }

    fn remember(&mut self, device: Device) -> AudioInterface {
        let index = self.interface_for_sink(&device.device_id()).0 as usize;
        let name = device.label();
        self.interface(
            index,
            if name.is_empty() {
                format!("Output {index}")
            } else {
                name
            },
        )
    }

    fn interface(&self, index: usize, name: String) -> AudioInterface {
        let id = InterfaceId(index as u64);
        let channel_counts = match self.state() {
            OutputState::Playing { interface, .. } if interface == id => {
                (1..=self.maximum.unwrap_or_default()).collect()
            }
            _ => Vec::new(),
        };
        AudioInterface {
            id,
            name,
            is_default: index == 0,
            channel_counts,
        }
    }

    pub async fn interfaces(&mut self) -> Result<Vec<AudioInterface>, OutputError> {
        let mut devices = vec![self.interface(0, "System default".into())];
        for device in outputs().await.map_err(backend)? {
            devices.push(self.remember(device.unchecked_into()));
        }
        Ok(devices)
    }

    pub async fn select_audio_output(&mut self) -> Result<AudioInterface, OutputError> {
        Ok(self.remember(prompt_output().await.map_err(backend)?))
    }

    fn key(&self, interface: InterfaceId) -> Result<&str, OutputError> {
        usize::try_from(interface.0)
            .ok()
            .and_then(|i| self.ids.get(i))
            .map(String::as_str)
            .ok_or(OutputError::Unavailable(interface))
    }

    pub async fn max_channel_count(&self, interface: InterfaceId) -> Result<u16, OutputError> {
        if let OutputState::Playing {
            interface: active, ..
        } = self.state()
        {
            if active == interface {
                return Ok(self.maximum.unwrap());
            }
        }
        let limit = channel_limit(self.key(interface)?, SAMPLE_RATE)
            .await
            .map_err(backend)?;
        Ok(limit.as_f64().unwrap_or_default() as u16)
    }

    pub fn plan(&self) -> Option<&OutputPlan> {
        self.plan.as_ref()
    }

    pub fn state(&self) -> OutputState {
        self.report.borrow().state
    }

    pub fn try_event(&mut self) -> Option<OutputEvent> {
        self.report.borrow_mut().events.pop_front()
    }

    pub fn stop(&mut self) -> Option<S> {
        self.stream = None;
        self.maximum = None;
        self.report.borrow_mut().set_state(OutputState::Stopped);
        self.source.borrow_mut().take()
    }
}

impl<S: AudioSource + 'static> Router<S> {
    pub async fn set_plan(&mut self, plan: OutputPlan) -> Result<(), OutputError> {
        if self.stream.is_some() {
            self.activate(&plan, &mut None).await?;
        }
        self.plan = Some(plan);
        Ok(())
    }

    pub async fn start(&mut self, source: S) -> Result<(), StartError<S>> {
        let mut source = Some(source);
        let result = match self.plan.clone() {
            _ if self.stream.is_some() => Err(OutputError::AlreadyStarted),
            None => Err(OutputError::MissingPlan),
            Some(plan) => self.activate(&plan, &mut source).await,
        };
        result.map_err(|error| StartError {
            error,
            source: source.unwrap(),
        })
    }

    async fn activate(
        &mut self,
        plan: &OutputPlan,
        source: &mut Option<S>,
    ) -> Result<(), OutputError> {
        let mut first_error = None;
        for target in std::iter::once(plan.primary()).chain(plan.fallbacks()) {
            let interface = target.interface;
            let frames = target
                .preferred_buffer_frames
                .map_or(512, NonZeroU32::get)
                .clamp(128, 4096);
            let (stream, maximum) = match self.prepare(target, frames as usize).await {
                Ok(pair) => pair,
                Err(error) => {
                    first_error.get_or_insert(error);
                    continue;
                }
            };
            if source.is_some() {
                self.source.replace(source.take());
            }
            if let Err(error) = stream.sink.connect(
                stream.render.as_ref().unchecked_ref(),
                stream.report.as_ref().unchecked_ref(),
            ) {
                if self.stream.is_none() {
                    *source = self.source.take();
                }
                return Err(backend(error));
            }
            self.stream = Some(stream);
            self.maximum = Some(maximum);
            self.report.borrow_mut().set_state(OutputState::Playing {
                interface,
                buffer_frames: NonZeroU32::new(frames),
            });
            return Ok(());
        }
        Err(first_error.unwrap())
    }

    async fn prepare(
        &self,
        target: &OutputTarget,
        frames: usize,
    ) -> Result<(Stream, u16), OutputError> {
        let interface = target.interface;
        let key = self.key(interface)?;
        let source = self.source.clone();
        let routing = target.routing.clone();
        let channels = routing.channels();
        if channels > 32 {
            return Err(OutputError::UnsupportedConfiguration(interface));
        }
        let mut scratch = std::array::from_fn(|_| vec![[0.; 2]; frames]);
        let mut samples = vec![0.; frames * usize::from(channels)];
        let render = Closure::wrap(Box::new(move || {
            let [a, b, c, d] = &mut scratch;
            let block = AudioBlock::new(a, b, c, d).unwrap();
            routing
                .render_and_mix(source.borrow_mut().as_mut().unwrap(), block, &mut samples)
                .unwrap();
            Float32Array::from(samples.as_slice())
        }) as Box<dyn FnMut() -> Float32Array>);
        let report = self.report.clone();
        let report = Closure::wrap(Box::new(move |lost| {
            let mut report = report.borrow_mut();
            if lost {
                report.emit(OutputEvent::InterfaceLost(interface));
                report.set_state(OutputState::WaitingForInterface);
            } else {
                report.emit(OutputEvent::Underrun(interface));
            }
        }) as Box<dyn FnMut(bool)>);
        let stream = Stream {
            sink: Sink::new(SAMPLE_RATE).map_err(backend)?,
            render,
            report,
        };
        let maximum = stream
            .sink
            .prepare(key, channels, include_str!("processor.js"))
            .await
            .map_err(backend)?
            .as_f64()
            .unwrap_or_default() as u16;
        if maximum < channels {
            return Err(OutputError::UnsupportedConfiguration(interface));
        }
        Ok((stream, maximum))
    }
}
