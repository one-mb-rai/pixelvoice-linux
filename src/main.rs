mod config_store;
mod focus;
mod injector;
mod overlay;

use std::sync::mpsc;
use std::thread;

use pixelvoice_core::audio::desktop::DesktopRecorder;
use pixelvoice_core::{
    transcribe_and_refine, AudioBuffer, DictationMode, HostAction, InputTargetInfo,
    OverlayController, SttBackend, VoiceCommand,
};

use crate::config_store::{
    config_path, download_default_whisper_model, load_or_create_config, save_config,
};
use crate::focus::{spawn_focus_watcher, FocusTarget, UiMessage};
use crate::injector::{init_portal_input, inject_text, notify, send_clear_all, send_undo};
use crate::overlay::spawn_floating_overlay;

fn main() {
    env_logger::init();

    let args: Vec<String> = std::env::args().collect();
    let always_show = args.iter().any(|a| a == "--always-show" || a == "-a");

    if args.iter().any(|a| a == "--download-whisper") {
        println!("Downloading ggml-base.en.bin (~142 MB)...");
        match download_default_whisper_model() {
            Ok(p) => {
                println!("Saved Whisper model to: {}", p.display());
                let mut cfg = load_or_create_config();
                cfg.whisper_model_path = p.to_string_lossy().into_owned();
                if cfg.api_key.trim().is_empty() {
                    cfg.backend = SttBackend::LocalWhisper;
                }
                let _ = save_config(&cfg);
            }
            Err(e) => {
                eprintln!("Download failed: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    let mut cfg = load_or_create_config();
    if let Some(pos) = args.iter().position(|a| a == "--backend") {
        if let Some(val) = args.get(pos + 1) {
            cfg.backend = match val.to_ascii_lowercase().as_str() {
                "gemini" => SttBackend::Gemini,
                "whisper" | "local" | "local_whisper" => SttBackend::LocalWhisper,
                "hybrid" | "hybrid_whisper_gemini" => SttBackend::HybridWhisperGemini,
                "mock" => SttBackend::Mock,
                other => {
                    eprintln!("Unknown backend '{other}', keeping {:?}", cfg.backend);
                    cfg.backend
                }
            };
        }
    }
    println!(
        "PixelVoice Linux started (backend={:?}, mode={:?}, config={})",
        cfg.backend,
        cfg.mode,
        config_path().display()
    );
    println!("Controls: Left-click mic = start/stop | Drag = move | Right-click = cycle backend | Middle-click = Rambler/Verbatim");

    let (tx, rx) = mpsc::channel::<UiMessage>();
    let overlay = spawn_floating_overlay(tx.clone(), always_show)
        .expect("failed to initialize X11 floating mic overlay");

    init_portal_input();
    spawn_focus_watcher(tx.clone());

    let mut controller = OverlayController::new(cfg);
    if always_show {
        let _ = controller.on_focus_changed(InputTargetInfo {
            is_editable: true,
            is_password: false,
            app_id: "always-show".into(),
            field_hint: "Active Window".into(),
            rect: None,
        });
        overlay.sync(controller.state());
    }

    let buffer = AudioBuffer::new();
    let mut recorder: Option<DesktopRecorder> = None;
    let mut last_focus: Option<FocusTarget> = None;

    while let Ok(msg) = rx.recv() {
        match msg {
            UiMessage::FocusChanged(target) => {
                let mut info = target.info.clone();
                if info.is_editable && !info.is_password {
                    last_focus = Some(target);
                } else if always_show && !info.is_password {
                    // Keep the mic active in --always-show mode even when an app doesn't emit AT-SPI editable state.
                    info.is_editable = true;
                }
                let _ = controller.on_focus_changed(info);
                overlay.sync(controller.state());
            }
            UiMessage::MicTapped => {
                let action = controller.on_mic_tapped();
                overlay.sync(controller.state());

                match action {
                    HostAction::StartAudioCapture => {
                        if recorder.is_none() {
                            println!("Listening...");
                            let tx_lvl = tx.clone();
                            match DesktopRecorder::start(buffer.clone(), move |lvl, count| {
                                let _ = tx_lvl.send(UiMessage::AudioLevel(lvl, count));
                            }) {
                                Ok(rec) => recorder = Some(rec),
                                Err(err) => {
                                    eprintln!("Audio capture error: {err}");
                                    controller.on_transcription_error(err.to_string());
                                    overlay.sync(controller.state());
                                    notify("PixelVoice Audio Error", &err.to_string());
                                }
                            }
                        }
                    }
                    HostAction::StopAudioCaptureAndTranscribe => {
                        if let Some(rec) = recorder.take() {
                            println!("Transcribing ({:?})...", controller.config().backend);
                            let samples_16k = rec.stop_and_take_16k();
                            let cfg = controller.config().clone();
                            let tx_done = tx.clone();
                            thread::spawn(move || match transcribe_and_refine(&samples_16k, &cfg) {
                                Ok(cmd) => {
                                    let _ = tx_done.send(UiMessage::TranscriptionDone(cmd));
                                }
                                Err(err) => {
                                    let _ = tx_done.send(UiMessage::TranscriptionError(
                                        err.to_string(),
                                    ));
                                }
                            });
                        } else {
                            controller.on_transcription_finished();
                            overlay.sync(controller.state());
                        }
                    }
                    _ => {}
                }
            }
            UiMessage::AudioLevel(lvl, count) => {
                controller.on_audio_progress(lvl, count);
                overlay.sync(controller.state());
            }
            UiMessage::TranscriptionDone(cmd) => {
                match cmd {
                    VoiceCommand::Undo => {
                        println!("Voice command: Undo");
                        send_undo();
                    }
                    VoiceCommand::ClearAll => {
                        println!("Voice command: ClearAll");
                        send_clear_all();
                    }
                    VoiceCommand::Text(text) => {
                        println!("Dictated: {text}");
                        inject_text(&text, last_focus.as_ref());
                    }
                }
                controller.on_transcription_finished();
                overlay.sync(controller.state());
            }
            UiMessage::TranscriptionError(err) => {
                eprintln!("Transcription failed: {err}");
                controller.on_transcription_error(&err);
                overlay.sync(controller.state());
                notify("PixelVoice Error", &err);
            }
            UiMessage::CycleBackend => {
                let mut cfg = controller.config().clone();
                cfg.backend = match cfg.backend {
                    SttBackend::Gemini => SttBackend::LocalWhisper,
                    SttBackend::LocalWhisper => SttBackend::HybridWhisperGemini,
                    SttBackend::HybridWhisperGemini => SttBackend::Mock,
                    SttBackend::OpenAiCompatible | SttBackend::Mock => SttBackend::Gemini,
                };
                let label = format!("{:?} ({:?})", cfg.backend, cfg.mode);
                println!("Switched backend -> {label}");
                let _ = save_config(&cfg);
                let _ = controller.update_config(cfg);
                overlay.sync(controller.state());
                notify("PixelVoice Backend", &label);
            }
            UiMessage::ToggleMode => {
                let mut cfg = controller.config().clone();
                cfg.mode = match cfg.mode {
                    DictationMode::Rambler => DictationMode::Verbatim,
                    DictationMode::Verbatim => DictationMode::Rambler,
                };
                let label = format!("{:?}", cfg.mode);
                println!("Switched mode -> {label}");
                let _ = save_config(&cfg);
                let _ = controller.update_config(cfg);
                overlay.sync(controller.state());
                notify("PixelVoice Mode", &label);
            }
        }
    }
}
