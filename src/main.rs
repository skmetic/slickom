//! slickom - a minicom-like serial terminal.
//!
//! Differences from minicom:
//! * Received text is kept as logical lines and wrapped when drawn, so
//!   resizing the terminal never loses or garbles history.
//! * Typing happens in a dedicated input line at the bottom that the serial
//!   stream can never overwrite.

mod app;
mod clipboard;
mod complete;
mod config;
mod editor;
mod scrollback;
mod select;
mod serial;
mod ui;

use std::ffi::OsString;
use std::io::stdout;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::{CommandFactory, Parser};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::style::Print;

use app::{App, AppEvent, BackspaceKey, Eol, Options, TabMode};
use serial::{FlowArg, ParityArg, PortSettings};

#[derive(Parser, Debug)]
#[command(
    version,
    about = "A minicom-like serial terminal with a resize-safe scrollback and a dedicated input line",
    after_help = "Options can also be set in ~/.config/slickom/config.toml (or $XDG_CONFIG_HOME/slickom/config.toml); see the README.",
    // Options from the config file come first; a later one wins.
    args_override_self = true
)]
struct Cli {
    /// Serial device, e.g. /dev/ttyUSB0 or /dev/cu.usbserial-1410.
    /// If omitted, the only USB serial port is used.
    device: Option<String>,

    /// Serial device (minicom style).
    #[arg(short = 'D', long = "device", conflicts_with = "device")]
    device_flag: Option<String>,

    /// Baud rate.
    #[arg(short, long, default_value_t = 115200)]
    baud: u32,

    /// Data bits.
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u8).range(5..=8))]
    data_bits: u8,

    /// Parity.
    #[arg(long, value_enum, default_value_t = ParityArg::None)]
    parity: ParityArg,

    /// Stop bits.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=2))]
    stop_bits: u8,

    /// Flow control.
    #[arg(long, value_enum, default_value_t = FlowArg::None)]
    flow: FlowArg,

    /// What Enter sends.
    #[arg(long, value_enum, default_value_t = Eol::Cr)]
    eol: Eol,

    /// What Backspace sends in character mode (also used to erase the
    /// device's line after a Tab completion).
    #[arg(long, value_enum, default_value_t = BackspaceKey::Bs)]
    backspace: BackspaceKey,

    /// Show what you send in the output (local echo).
    #[arg(short, long)]
    echo: bool,

    /// Show a timestamp in front of every line.
    #[arg(short, long)]
    timestamps: bool,

    /// Start in character mode (every key goes straight to the device).
    #[arg(short = 'c', long)]
    char_mode: bool,

    /// Capture received lines to this file (appends).
    #[arg(short = 'C', long, value_name = "FILE")]
    capture: Option<PathBuf>,

    /// Number of lines kept in the scrollback.
    #[arg(long, default_value_t = 100_000)]
    scrollback: usize,

    /// Do not capture the mouse: leave it to the terminal. The wheel then no
    /// longer scrolls the output, and text is selected by the terminal
    /// instead of slickom.
    #[arg(long)]
    no_mouse: bool,

    /// What Tab does in line mode: `device` asks the device to complete the
    /// partial command (falling back to words seen earlier), `words` uses
    /// only words seen earlier, `send` sends the text + TAB unchanged.
    #[arg(long, value_enum, default_value_t = TabMode::Device)]
    tab: TabMode,

    /// File with extra words for Tab completion (whitespace separated, for
    /// example a list of commands).
    #[arg(short = 'w', long, value_name = "FILE")]
    words: Option<PathBuf>,

    /// Use the options of this profile from the config file
    /// ([profile.NAME]).
    #[arg(short, long, value_name = "NAME")]
    profile: Option<String>,

    /// Config file to use instead of ~/.config/slickom/config.toml.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,

    /// List serial ports and exit.
    #[arg(short, long)]
    list: bool,
}

/// Parse the command line, with the options from the config file in front
/// of it.
fn parse_cli(argv: Vec<OsString>) -> Result<Cli> {
    let cli = Cli::parse_from(&argv);
    let config = config::read(cli.config.as_deref())?;
    merge(cli, argv, config)
}

fn merge(cli: Cli, argv: Vec<OsString>, config: Option<(PathBuf, String)>) -> Result<Cli> {
    let Some((path, text)) = config else {
        if let Some(name) = &cli.profile {
            let path = config::default_path().unwrap_or_default();
            bail!(
                "profile `{name}` asked for, but there is no config file ({})",
                path.display()
            );
        }
        return Ok(cli);
    };
    let has_device = cli.device.is_some() || cli.device_flag.is_some();
    let in_file = |e: anyhow::Error| anyhow!("{}: {e:#}", path.display());
    let args = config::args(&text, cli.profile.as_deref(), &Cli::command(), has_device)
        .map_err(in_file)?;
    if args.is_empty() {
        return Ok(cli);
    }
    // Check the file's options on their own first, so that a mistake in
    // them is reported as one in the file.
    let argv0 = argv.first().cloned().unwrap_or_else(|| "slickom".into());
    let clap_msg = |e: clap::Error| {
        let s = e.to_string();
        let first = s.lines().next().unwrap_or_default();
        first.strip_prefix("error: ").unwrap_or(first).to_string()
    };
    Cli::try_parse_from(std::iter::once(argv0.clone()).chain(args.iter().map(OsString::from)))
        .map_err(|e| in_file(anyhow!(clap_msg(e))))?;
    let merged = std::iter::once(argv0)
        .chain(args.into_iter().map(OsString::from))
        .chain(argv.into_iter().skip(1));
    Ok(Cli::parse_from(merged))
}

/// Report mouse buttons, the wheel and motion while a button is held (xterm
/// mode 1002, for selecting text) in SGR encoding (1006). Not every mouse
/// move (1003), which would redraw all the time.
const MOUSE_ON: &str = "\x1b[?1002h\x1b[?1006h";
const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1002l";

fn main() {
    if let Err(e) = run() {
        eprintln!("slickom: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = parse_cli(std::env::args_os().collect())?;

    if cli.list {
        let ports = serial::list_ports();
        if ports.is_empty() {
            println!("No serial ports found.");
        }
        for p in ports {
            println!("{:<32} {}", p.port_name, serial::describe(&p));
        }
        return Ok(());
    }

    let path = match cli.device.clone().or(cli.device_flag.clone()) {
        Some(p) => p,
        None => serial::auto_select().map_err(anyhow::Error::msg)?,
    };
    let settings = PortSettings {
        path,
        baud: cli.baud,
        data_bits: cli.data_bits,
        parity: cli.parity,
        stop_bits: cli.stop_bits,
        flow: cli.flow,
    };
    let port = serial::open(&settings).with_context(|| format!("cannot open {}", settings.path))?;
    let mut writer = port
        .try_clone()
        .context("cannot clone the serial port handle")?;
    writer.set_timeout(Duration::from_secs(2))?;
    let _ = writer.write_data_terminal_ready(true);
    let _ = writer.write_request_to_send(true);

    if !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        bail!("stdout is not a terminal");
    }

    let settings = Arc::new(Mutex::new(settings));
    let (tx, rx) = mpsc::channel();
    serial::spawn_reader(port, settings.clone(), tx.clone());
    thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if tx.send(AppEvent::Term(ev)).is_err() {
                break;
            }
        }
    });

    let words = match &cli.words {
        Some(p) => std::fs::read_to_string(p)
            .with_context(|| format!("cannot read word list {}", p.display()))?
            .split_whitespace()
            .map(String::from)
            .collect(),
        None => Vec::new(),
    };
    let opts = Options {
        tab: cli.tab,
        words,
        eol: cli.eol,
        backspace: cli.backspace,
        echo: cli.echo,
        timestamps: cli.timestamps,
        char_mode: cli.char_mode,
        mouse: !cli.no_mouse,
        scrollback: cli.scrollback,
        capture: cli.capture,
    };
    let mut app = App::new(&opts, settings, writer);

    let mut terminal = ratatui::try_init().context("cannot set up the terminal")?;
    let _ = execute!(stdout(), EnableBracketedPaste);
    let mut mouse_on = false;
    let result = (|| -> Result<()> {
        loop {
            if app.mouse != mouse_on {
                mouse_on = app.mouse;
                if mouse_on {
                    execute!(stdout(), Print(MOUSE_ON))?;
                } else {
                    execute!(stdout(), Print(MOUSE_OFF))?;
                }
            }
            terminal.draw(|f| ui::draw(f, &mut app))?;

            // Wait for something to happen, then take everything that is
            // queued (bounded, so a flood of data cannot starve drawing).
            // A pending Tab completion query needs waking up on time.
            let wait = app
                .deadline()
                .map_or(Duration::from_millis(500), |d| {
                    d.saturating_duration_since(Instant::now())
                })
                .min(Duration::from_millis(500));
            match rx.recv_timeout(wait) {
                Ok(ev) => app.handle(ev),
                Err(RecvTimeoutError::Timeout) => {
                    app.tick();
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(15) {
                match rx.try_recv() {
                    Ok(ev) => app.handle(ev),
                    Err(_) => break,
                }
            }
            app.tick();
            if let Some(text) = app.copy_request.take() {
                let msg = clipboard::copy(&text);
                app.flash(msg);
            }
            if app.quit {
                break;
            }
        }
        Ok(())
    })();

    let _ = execute!(stdout(), DisableBracketedPaste, DisableMouseCapture);
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
timestamps = true
baud = 9600

[profile.joan]
device = "/dev/joan"
tab = "words"
no-mouse = true

[profile.fast]
baud = "921600"
timestamps = false
"#;

    fn cli(args: &[&str], text: &str) -> Result<Cli> {
        let argv: Vec<OsString> = std::iter::once("slickom")
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect();
        let first = Cli::try_parse_from(&argv)?;
        merge(first, argv, Some(("test.toml".into(), text.to_string())))
    }

    #[test]
    fn top_level_options_apply_without_a_profile() {
        let c = cli(&[], CONFIG).unwrap();
        assert_eq!(c.baud, 9600);
        assert!(c.timestamps);
        assert!(!c.no_mouse);
        assert_eq!(c.device_flag, None);
    }

    #[test]
    fn a_profile_adds_to_the_top_level_and_the_command_line_wins() {
        let c = cli(&["-p", "joan"], CONFIG).unwrap();
        assert_eq!(c.device_flag.as_deref(), Some("/dev/joan"));
        assert_eq!(c.tab, TabMode::Words);
        assert!(c.no_mouse && c.timestamps);
        assert_eq!(c.baud, 9600);

        let c = cli(&["-p", "fast", "-b", "115200"], CONFIG).unwrap();
        assert_eq!(c.baud, 115200);
        // `false` in a profile cannot turn off a flag set at the top level.
        assert!(c.timestamps);

        // A device on the command line replaces the profile's.
        let c = cli(&["-p", "joan", "/dev/other"], CONFIG).unwrap();
        assert_eq!(c.device.as_deref(), Some("/dev/other"));
        assert_eq!(c.device_flag, None);
    }

    #[test]
    fn mistakes_in_the_file_name_the_file() {
        let err = |args: &[&str], text: &str| format!("{:#}", cli(args, text).unwrap_err());
        assert!(err(&["-p", "nope"], CONFIG).contains("profiles: fast, joan"));
        assert!(err(&[], "bogus = 1").contains("unknown option `bogus`"));
        assert!(err(&[], "baud = \"fast\"").starts_with("test.toml: invalid value"));
        assert!(err(&[], "echo = \"yes\"").contains("must be true or false"));
        assert!(err(&[], "profile = \"joan\"").contains("must be a table"));
        assert!(err(&[], "list = true").contains("cannot be set"));
        assert!(err(&[], "baud = ").contains("not valid TOML"));
    }
}
