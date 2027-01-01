//! Los avisos nativos sólo marcan cambios. El propietario decide cuándo y
//! en qué hilo consultar los dispositivos, agrupando ráfagas de notificaciones.

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::NSApplicationDidChangeScreenParametersNotification;
use objc2_av_foundation::{AVCaptureDeviceWasConnectedNotification, AVCaptureDeviceWasDisconnectedNotification};
use objc2_core_audio::{
    AudioObjectAddPropertyListenerBlock, AudioObjectPropertyAddress, AudioObjectRemovePropertyListenerBlock,
    kAudioHardwarePropertyDefaultInputDevice, kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
    kAudioObjectSystemObject,
};
use objc2_foundation::{NSNotification, NSNotificationCenter};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

type Listener = RcBlock<dyn Fn(u32, NonNull<AudioObjectPropertyAddress>)>;

pub struct DeviceEvents {
    devices: Arc<AtomicBool>,
    displays: Arc<AtomicBool>,
    observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    default_input: Option<Listener>,
    listen_input: bool,
}

fn input_address() -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyDefaultInputDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

impl Default for DeviceEvents {
    fn default() -> Self {
        let devices = Arc::new(AtomicBool::new(false));
        let displays = Arc::new(AtomicBool::new(true));
        let center = NSNotificationCenter::defaultCenter();
        let mut observers = Vec::new();
        // SAFETY: constantes de los frameworks enlazados. El centro copia los
        // bloques, que sólo capturan un Arc y admiten llamadas concurrentes.
        unsafe {
            for (name, flag) in [
                (AVCaptureDeviceWasConnectedNotification, &devices),
                (AVCaptureDeviceWasDisconnectedNotification, &devices),
                (NSApplicationDidChangeScreenParametersNotification, &displays),
            ] {
                let flag = flag.clone();
                let block = RcBlock::new(move |_: NonNull<NSNotification>| flag.store(true, Ordering::Relaxed));
                observers.push(center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block));
            }
        }
        let changed = devices.clone();
        let listener: Listener = RcBlock::new(move |_: u32, _: NonNull<AudioObjectPropertyAddress>| {
            changed.store(true, Ordering::Relaxed);
        });
        // SAFETY: CoreAudio copia el bloque y lee la dirección durante la llamada.
        let status = unsafe {
            AudioObjectAddPropertyListenerBlock(
                kAudioObjectSystemObject as u32, NonNull::from(&mut input_address()),
                Some(DispatchQueue::main()), RcBlock::as_ptr(&listener),
            )
        };
        Self { devices, displays, observers, default_input: (status == 0).then_some(listener), listen_input: true }
    }
}

impl DeviceEvents {
    /// Versión sin observadores nativos (para pruebas headless sin IPC con CoreAudio).
    pub fn inert() -> Self {
        Self {
            devices: Arc::new(AtomicBool::new(false)),
            displays: Arc::new(AtomicBool::new(true)),
            observers: Vec::new(),
            default_input: None,
            listen_input: false,
        }
    }

    pub fn take_devices(&self) -> bool {
        self.devices.swap(false, Ordering::Relaxed) || (self.listen_input && self.default_input.is_none())
    }

    pub fn take_displays(&self) -> bool {
        self.displays.swap(false, Ordering::Relaxed)
    }
}

impl Drop for DeviceEvents {
    fn drop(&mut self) {
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: se retiran los mismos tokens y el mismo bloque registrados arriba.
        unsafe {
            for observer in &self.observers {
                center.removeObserver((**observer).as_ref());
            }
            if let Some(listener) = &self.default_input {
                AudioObjectRemovePropertyListenerBlock(
                    kAudioObjectSystemObject as u32, NonNull::from(&mut input_address()),
                    Some(DispatchQueue::main()), RcBlock::as_ptr(listener),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_notifications_are_coalesced() {
        let events = DeviceEvents::default();
        assert!(events.take_displays());
        assert!(!events.take_displays());
        let center = NSNotificationCenter::defaultCenter();
        for _ in 0..3 {
            // SAFETY: notificación sin objeto ni información adicional.
            unsafe { center.postNotificationName_object(NSApplicationDidChangeScreenParametersNotification, None) };
        }
        assert!(events.take_displays());
        assert!(!events.take_displays());
    }
}
