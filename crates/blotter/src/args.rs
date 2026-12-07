pub const USAGE: &str = "\
Usage: blotter [OPTIONS]

Options:
  --gles               Use OpenGL ES 3.0 even where desktop GL 3.3 is available
  --smoke-frames <N>   Draw N frames, check the preview rendered, then exit
                       (exit code 0 = pass, 1 = fail). Used by CI.
  --dump-frame <PATH>  With --smoke-frames: save the last frame as a PNG
  -h, --help           Show this help";

#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub force_gles: bool,
    pub smoke_frames: Option<u64>,
    pub dump_frame: Option<std::path::PathBuf>,
    pub help: bool,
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
                smoke_frames: Some(5),
                dump_frame: None,
                help: false
            }
        );
        assert!(parse("--smoke-frames").is_err());
        assert!(parse("--smoke-frames x").is_err());
        assert!(parse("--bogus").is_err());
        assert!(parse("--dump-frame x.png").is_err());
        assert!(parse("--smoke-frames 1 --dump-frame x.png").is_ok());
    }
}
