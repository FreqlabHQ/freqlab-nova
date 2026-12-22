//! MIDI between the editor and the DSP: `nova.midi.listen` (the host's MIDI and SysEx to
//! the editor), `nova.midi.sysex`, `nova.midi.send` and `nova.notes.send`; and MIDI learn:
//! `nova.midi.learn`, `nova.midi.forget`, `nova.midi.map`.

use std::rc::Rc;
use std::sync::atomic::Ordering;

use serde_json::json;
use wxp::WxpCommandHandler;

use super::EditorSession;

/// The MIDI map for the editor: `{ learn, learning, assignments: [{ id, channel, controller }] }`.
fn midi_map(shared: &crate::shared::Shared) -> serde_json::Value {
    let id = |index: usize| shared.info.params.get(index).map(|param| param.id);
    json!({
        "learn": shared.info.midi_learn,
        "learning": shared.midi.map.learning().and_then(id),
        "assignments": shared
            .midi.map
            .assignments()
            .into_iter()
            .filter_map(|a| Some(json!({
                "id": id(a.param)?,
                "channel": a.channel,
                "controller": crate::controller_name(a.controller),
            })))
            .collect::<Vec<_>>(),
    })
}

/// The learnable parameter with host ID `id`.
fn learnable(shared: &crate::shared::Shared, id: u32) -> Result<usize, String> {
    if !shared.info.midi_learn {
        return Err("MIDI learn is off (plugin.toml [midi] learn)".to_string());
    }
    let index = shared
        .params
        .index_of(id)
        .ok_or_else(|| format!("no parameter with ID {id}"))?;
    if shared.info.params[index].readonly {
        return Err("an output parameter can't learn a controller".to_string());
    }
    Ok(index)
}

pub(super) fn register(handler: &Rc<WxpCommandHandler>, session: &Rc<EditorSession>) {
    {
        let session = session.clone();
        handler.register_sync("nova.midi.learn", move |ctx| {
            let id = ctx.arg::<u32>("id").map_err(|e| e.to_string())?;
            let on = ctx.arg::<bool>("on").unwrap_or(true);
            let index = learnable(&session.shared, id)?;
            session.shared.midi.map.learn(on.then_some(index));
            Ok::<_, String>(midi_map(&session.shared))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.midi.forget", move |ctx| {
            let id = ctx.arg::<u32>("id").map_err(|e| e.to_string())?;
            let index = learnable(&session.shared, id)?;
            session.shared.midi.map.forget(index);
            session.shared.save_midi_map_changes();
            Ok::<_, String>(midi_map(&session.shared))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.midi.map", move |_| {
            Ok::<_, String>(midi_map(&session.shared))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.midi.listen", move |ctx| {
            let on = ctx.arg::<bool>("on").map_err(|e| e.to_string())?;
            // Nothing stale from an earlier listener (this thread is the queues' reader).
            while session.shared.editor.midi.pop().is_some() {}
            session.shared.editor.host_sysex.clear();
            session
                .shared
                .editor
                .midi_wanted
                .store(on, Ordering::Relaxed);
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.midi.sysex", move |ctx| {
            let bytes = ctx.arg::<Vec<u8>>("bytes").map_err(|e| e.to_string())?;
            crate::shared::sysex_queue::check_editor_sysex(&bytes)?;
            if !session.shared.editor.sysex.push(&bytes) {
                return Err("the SysEx queue is full".to_string());
            }
            session.shared.host.lifecycle.request_process();
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.midi.send", move |ctx| {
            let messages = ctx
                .arg::<Vec<[u8; 3]>>("messages")
                .map_err(|e| e.to_string())?;
            send_editor_midi(&session.shared, &messages)?;
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
    {
        let session = session.clone();
        handler.register_sync("nova.notes.send", move |ctx| {
            #[derive(serde::Deserialize)]
            struct EditorNote {
                on: bool,
                key: u8,
                #[serde(default = "default_velocity")]
                velocity: f32,
                #[serde(default)]
                channel: u8,
            }
            fn default_velocity() -> f32 {
                0.8
            }
            let notes = ctx
                .arg::<Vec<EditorNote>>("notes")
                .map_err(|e| e.to_string())?;
            for note in notes {
                if note.key > 127 || note.channel > 15 {
                    return Err("key must be 0..=127 and channel 0..=15".to_string());
                }
                let event = if note.on {
                    crate::Event {
                        time: 0,
                        kind: crate::EventKind::NoteOn {
                            key: note.key,
                            channel: note.channel,
                            velocity: note.velocity.clamp(0.0, 1.0),
                            note_id: -1,
                            port: 0,
                        },
                    }
                } else {
                    crate::Event {
                        time: 0,
                        kind: crate::EventKind::NoteOff {
                            key: Some(note.key),
                            channel: Some(note.channel),
                            velocity: 0.0,
                            note_id: -1,
                            port: 0,
                        },
                    }
                };
                if !session.shared.editor.notes.push(event) {
                    return Err("note queue is full".to_string());
                }
            }
            // The on-screen keyboard must play a synth the host put to sleep when it went
            // quiet (CLAP host.request_process wakes it).
            session.shared.host.lifecycle.request_process();
            Ok::<_, String>(json!({ "ok": true }))
        });
    }
}

/// MIDI channel messages from the editor, into the next block's notes as if from a MIDI
/// input. All are checked before any is queued.
pub(super) fn send_editor_midi(
    shared: &crate::shared::Shared,
    messages: &[[u8; 3]],
) -> Result<(), String> {
    // Channel messages only: system messages and SysEx don't come from editors.
    if let Some(bad) = messages
        .iter()
        .find(|data| !(0x80..0xf0).contains(&data[0]) || data[1] > 127 || data[2] > 127)
    {
        return Err(format!("not a MIDI channel message: {bad:?}"));
    }
    for &data in messages {
        let event = crate::events::from_midi(&nova_plugin_api::MidiEvent {
            time: 0,
            port_index: 0,
            data,
        });
        if let Some(event) = event
            && !shared.editor.notes.push(event)
        {
            return Err("note queue is full".to_string());
        }
    }
    shared.host.lifecycle.request_process();
    Ok(())
}
