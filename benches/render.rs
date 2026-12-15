use std::fs;

use criterion::{Criterion, criterion_group, criterion_main};
use giallo::{HighlightOptions, HtmlRenderer, Registry, RenderOptions, TerminalRenderer, ThemeVariant};

const SAMPLES: &[(&str, &str)] = &[
    ("javascript", "src/fixtures/samples/jquery.js"),
    ("rust", "grammars-themes/samples/rust.sample"),
    ("python", "grammars-themes/samples/python.sample"),
    ("html", "grammars-themes/samples/html.sample"),
];

fn bench_name(grammar: &'static str, path: &str) -> &'static str {
    if path.contains("jquery") {
        "jquery"
    } else {
        grammar
    }
}

fn render_html(c: &mut Criterion) {
    let registry = Registry::load_from_file("builtin.zst").unwrap();
    let mut group = c.benchmark_group("render html");
    for &(grammar, path) in SAMPLES {
        let content = fs::read_to_string(path).unwrap();
        let options = HighlightOptions::new(grammar, ThemeVariant::Single("vitesse-black"));
        let highlighted = registry.highlight(&content, &options).unwrap();

        group.bench_function(bench_name(grammar, path), |b| {
            b.iter(|| {
                let render_options = RenderOptions {
                    show_line_numbers: true,
                    ..Default::default()
                };
                HtmlRenderer::default().render(&highlighted, &render_options)
            });
        });
    }
    group.finish();
}

fn render_terminal(c: &mut Criterion) {
    let registry = Registry::load_from_file("builtin.zst").unwrap();
    let mut group = c.benchmark_group("render html");
    for &(grammar, path) in SAMPLES {
        let content = fs::read_to_string(path).unwrap();
        let options = HighlightOptions::new(grammar, ThemeVariant::Single("vitesse-black"));
        let highlighted = registry.highlight(&content, &options).unwrap();

        group.bench_function(bench_name(grammar, path), |b| {
            b.iter(|| {
                let render_options = RenderOptions {
                    show_line_numbers: true,
                    ..Default::default()
                };
                TerminalRenderer::default().render(&highlighted, &render_options)
            });
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    render_html,
    render_terminal,
);
criterion_main!(benches);
