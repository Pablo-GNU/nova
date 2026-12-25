use std::io::{self, BufRead};
use nova_proto::{decode_frame, Message};

fn run() -> Result<(), Box<dyn std::error::Error>> {
    for line in io::stdin().lock().lines() {
        let env = decode_frame(&line?)?;
        let fields = match env.message {
            Message::Hello(p) => {
                let caps = p.capabilities.ok_or("missing capabilities")?;
                let audio = caps.audio_out.ok_or("missing audio_out")?;
                let screen = caps.screen.ok_or("missing screen")?;
                format!("hello node_id={:?} version={:?} protocol={} minor={} os={:?} children={:?} app={:?} audio={:?}/{:?}/{} screen={}/{}/{:?}/{}", p.node_id, p.client_version, p.protocol_version, p.protocol_minor, p.os, p.child_nodes, p.app, audio.codecs, audio.sample_rates, audio.channels, screen.width, screen.height, screen.color, screen.fps_max)
            }
            Message::Heartbeat(p) => format!("heartbeat timestamp={}", p.timestamp_ms),
            Message::ControlVoiceSet(p) => format!("control.voice.set speak={}", p.speak),
            Message::ControlListenStart(p) => format!("control.listen.start format={:?} rate={} channels={} max_ms={:?}", p.format, p.rate, p.channels, p.max_ms),
            Message::ControlListenCancel(p) => format!("control.listen.cancel stream_id={}", p.stream_id),
            Message::ControlSpeakCancel(p) => format!("control.speak.cancel stream_id={}", p.stream_id),
            Message::ControlSpeakDone(p) => format!("control.speak.done stream_id={}", p.stream_id),
            _ => return Err("unexpected or unknown message type".into()),
        };
        println!("v={} id={} node={:?} ref={:?} {}", env.v, env.id, env.node, env.r#ref, fields);
    }
    Ok(())
}
fn main() { if let Err(e) = run() { eprintln!("{e}"); std::process::exit(1); } }
