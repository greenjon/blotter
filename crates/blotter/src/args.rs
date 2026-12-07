pub const USAGE: &str = "\
Usage: blotter [OPTIONS]

Options:
  --gles               Use OpenGL ES 3.0 even where desktop GL 3.3 is available
  --project <PATH>     Open a project file
  --fresh              Start with a new project instead of resuming the last
                       session (the autosave is replaced once you edit)
  --pipewire <NODE>    Show the PipeWire video source with this node.name on
                       the first surface
  --output <N>         Open the fullscreen output on monitor N (0 = first)
  --show               Start in show mode (the mapping can't be edited)
  --scene <N|NAME>     Start in this scene: its number in the list (1 =
                       first) or its name
  --supervise          Run Blotter again whenever it crashes (\"Start at
                       login\" uses this); closing it normally stops
  --smoke-frames <N>   Draw N frames, check the preview rendered, then exit
                       (exit code 0 = pass, 1 = fail). With --pipewire, also
                       waits for a video frame. Never resumes or autosaves.
                       Used by CI.
  --dump-frame <PATH>  With --smoke-frames: save the last editor frame as a
                       PNG, and the output window's as <PATH stem>-output.png
  -h, --help           Show this help";

#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub force_gles: bool,
    pub project: Option<std::path::PathBuf>,
    pub fresh: bool,
    pub pipewire: Option<String>,
    pub output: Option<usize>,
    pub show: bool,
    pub scene: Option<String>,
    pub smoke_frames: Option<u64>,
    pub dump_frame: Option<std::path::PathBuf>,
    pub help: bool,
    pub supervise: bool,
}

impl Args {
    pub fn parse(mut it: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut args = Args::default();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--gles" => args.force_gles = true,
                "--smoke-frames" => {
                    let n = it.next().ok_or("--smoke-frames needs a number")?;
                    let n: u64 = n.parse().map_err(|_| format!("not a frame count: {n}"))?;
                    args.smoke_frames = Some(n.max(1));
                }
                "--fresh" => args.fresh = true,
                "--show" => args.show = true,
                "--supervise" => args.supervise = true,
                "--scene" => args.scene = Some(it.next().ok_or("--scene needs a number or name")?),
                "--project" => {
                    args.project = Some(it.next().ok_or("--project needs a path")?.into());
                }
                "--pipewire" => {
                    args.pipewire = Some(it.next().ok_or("--pipewire needs a node name")?);
                }
                "--output" => {
                    let n = it.next().ok_or("--output needs a monitor number")?;
                    args.output = Some(
                        n.parse()
                            .map_err(|_| format!("not a monitor number: {n}"))?,
                    );
                }
                "--dump-frame" => {
                    let path = it.next().ok_or("--dump-frame needs a path")?;
                    args.dump_frame = Some(path.into());
                }
                "-h" | "--help" => args.help = true,
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        if args.dump_frame.is_some() && args.smoke_frames.is_none() {
            return Err("--dump-frame only works with --smoke-frames".into());
        }
        Ok(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Args, String> {
        Args::parse(s.split_whitespace().map(String::from))
    }

    #[test]
    fn parses_flags() {
        assert_eq!(
            parse("--gles --smoke-frames 5").unwrap(),
            Args {
                force_gles: true,
                project: None,
                fresh: false,
                pipewire: None,
                output: None,
                show: false,
                scene: None,
                smoke_frames: Some(5),
                dump_frame: None,
                help: false,
                supervise: false,
            }
        );
        assert!(parse("--smoke-frames").is_err());
        assert!(parse("--smoke-frames x").is_err());
        assert!(parse("--bogus").is_err());
        assert!(parse("--dump-frame x.png").is_err());
        assert!(parse("--smoke-frames 1 --dump-frame x.png").is_ok());
        let a = parse("--pipewire cam --output 1").unwrap();
        assert_eq!((a.pipewire.as_deref(), a.output), (Some("cam"), Some(1)));
        assert!(parse("--output x").is_err());
    }
}
