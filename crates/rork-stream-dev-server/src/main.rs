//! Serves `POST /offer` and streams a looped H.264 file to one viewer.
//!
//! Usage: `rork-stream-dev-server [--listen 127.0.0.1:8080] [--ip 127.0.0.1] [--fps 30]
//! [--rotation 0] <file.h264>`. An Annex B stream carries no frame rate, so `--fps` sets the pace
//! and should match the clip. `--rotation` tells the viewer to turn the picture that many degrees
//! clockwise.

use std::net::{IpAddr, TcpListener};

use rork_stream_dev_server::{Sender, Video};

fn main() -> std::io::Result<()> {
    let mut listen = "127.0.0.1:8080".to_owned();
    let mut ip: IpAddr = [127, 0, 0, 1].into();
    let mut fps = 30;
    let mut rotation: u16 = 0;
    let mut file = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" => listen = args.next().expect("--listen needs an address"),
            "--ip" => {
                ip = args
                    .next()
                    .expect("--ip needs an address")
                    .parse()
                    .expect("an IP address")
            }
            "--fps" => fps = args.next().expect("--fps needs a number").parse().expect("a number"),
            "--rotation" => {
                rotation = args
                    .next()
                    .expect("--rotation needs 0, 90, 180 or 270")
                    .parse()
                    .expect("a number")
            }
            path => file = Some(path.to_owned()),
        }
    }
    if fps == 0 {
        eprintln!("--fps must be at least 1");
        std::process::exit(2);
    }
    if !rotation.is_multiple_of(90) || rotation >= 360 {
        eprintln!("--rotation must be 0, 90, 180 or 270");
        std::process::exit(2);
    }
    let Some(path) = file else {
        eprintln!("usage: rork-stream-dev-server [--listen ADDR] [--ip IP] [--fps N] [--rotation DEGREES] <file.h264>");
        std::process::exit(2);
    };
    let video = Video::from_annex_b(&std::fs::read(&path)?, fps)?;
    eprintln!("{} frames at {fps} fps, POST http://{listen}/offer", video.frames.len());
    let listener = TcpListener::bind(&listen)?;
    let sender = Sender::new(video, ip);
    sender.set_rotation(rotation);
    sender.serve(listener);
    Ok(())
}
