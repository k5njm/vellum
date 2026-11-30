mod app;
mod editor;
mod export;
mod highlight;
mod images;
mod io;
mod markdown;
mod theme;
mod ui;

use crate::app::VellumApp;
use crate::export::{export_html_file, export_pdf_file};
use crate::highlight::CodeHighlighter;
use crate::io::read_markdown_file;
use crate::theme::ThemeWatcher;
use clap::Parser;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(
    name = "vellum",
    version,
    about = "Fast, local, memory-safe Rust WYSIWYG Markdown editor"
)]
struct Cli {
    /// Optional Markdown file or workspace folder to open
    path: Option<PathBuf>,

    /// Headlessly export the input Markdown file to a sanitized HTML file
    #[arg(long, value_name = "OUTPUT_HTML")]
    export_html: Option<PathBuf>,

    /// Headlessly export the input Markdown file to a PDF file
    #[arg(long, value_name = "OUTPUT_PDF")]
    export_pdf: Option<PathBuf>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    // Headless CLI export mode (no display required)
    if cli.export_html.is_some() || cli.export_pdf.is_some() {
        let Some(input_path) = cli.path else {
            eprintln!("error: provide an input Markdown file when using --export-html or --export-pdf");
            return ExitCode::FAILURE;
        };
        let (content, _) = match read_markdown_file(&input_path) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        };
        let title = input_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Document");
        let base_dir = input_path.parent();
        let highlighter = CodeHighlighter::new();
        let theme = ThemeWatcher::new();

        if let Some(html_out) = cli.export_html {
            if let Err(e) = export_html_file(&html_out, &content, title, &highlighter, &theme.palette)
            {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        }
        if let Some(pdf_out) = cli.export_pdf {
            if let Err(e) =
                export_pdf_file(&pdf_out, &content, title, base_dir, &highlighter, &theme.palette)
            {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        }
        return ExitCode::SUCCESS;
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("vellum")
            .with_title("Vellum")
            .with_inner_size([1180.0, 780.0])
            .with_min_inner_size([640.0, 420.0]),
        ..Default::default()
    };

    match eframe::run_native(
        "Vellum",
        options,
        Box::new(move |cc| Ok(Box::new(VellumApp::new(cc, cli.path)))),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("vellum failed to start: {e}");
            ExitCode::FAILURE
        }
    }
}
