//! Audio clients that belong to no single device: every app but this one, and
//! whatever the default output is at the moment.

use std::mem::{ManuallyDrop, size_of};
use std::sync::mpsc::{self, Sender};

use windows::Win32::Foundation::E_UNEXPECTED;
use windows::Win32::Media::Audio::{
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioClient, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
};
use windows::Win32::System::Com::BLOB;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{Error, HRESULT, IUnknown, Interface, PCWSTR, Ref, Result, implement, w};

/// `DEVINTERFACE_AUDIO_RENDER` as text. Windows moves a client made with it to
/// the new device when the default output changes.
const DEFAULT_OUTPUT: PCWSTR = w!("{E6327CAD-DCEC-4949-AE8A-991E976A79D2}");

pub fn default_output() -> Result<IAudioClient> {
    activate(DEFAULT_OUTPUT, None)
}

pub fn other_apps() -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: std::process::id(),
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // Dropping a PROPVARIANT frees its blob, and this one is on the stack.
    let variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&raw mut params).cast(),
                    },
                },
            }),
        },
    });
    activate(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, Some(&*variant))
}

/// Waits for the answer, so `params` outlive the call.
fn activate(path: PCWSTR, params: Option<*const PROPVARIANT>) -> Result<IAudioClient> {
    let (sender, answered) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Answer(sender).into();
    let operation =
        unsafe { ActivateAudioInterfaceAsync(path, &IAudioClient::IID, params, &handler)? };
    answered.recv().map_err(|_| Error::from(E_UNEXPECTED))?;

    let mut result = HRESULT(0);
    let mut client: Option<IUnknown> = None;
    unsafe { operation.GetActivateResult(&mut result, &mut client)? };
    result.ok()?;
    client.ok_or_else(|| Error::from(E_UNEXPECTED))?.cast()
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Answer(Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Answer_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}
