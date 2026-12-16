mod core;
mod favicon;
mod gui;
mod lists;
mod proxy;
mod store;
#[cfg(windows)]
mod webview2_filter;

use std::process::ExitCode;

const HELP: &str = "\
rustbrave 1.0.0
Usage:
  rustbrave                      launch the browser
  rustbrave resolve <text>       print the URL for address-bar text
  rustbrave blocked <url>        print blocked or allowed
  rustbrave lists                print the filter lists and their rule counts
  rustbrave list-add <path>      copy a filter list into the filters folder
  rustbrave list-remove <name>   delete a filter list
  rustbrave download-name <url> [filename]  print the sanitized download filename
  rustbrave search-url <engine> <text>  print the search URL for an engine
  rustbrave suggest <text>       print ranked local suggestions (url, title, kind)
  rustbrave theme [light|dark|system]  print or set the theme setting
  rustbrave blocker [on|off]    print or set the master blocker switch
  rustbrave shields <url> [up|down]  print or set shields for a site
  rustbrave tile <host>          print the letter-tile fallback for a host
  rustbrave favicon-path <url>   print the cached favicon filename for a URL
  rustbrave --help               show this help
  rustbrave --version            show the version
";

fn main() -> ExitCode {
    ExitCode::from(run())
}

fn run() -> u8 {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    match args.as_slice() {
        [] => gui::launch(),
        [arg] if arg == "--version" => {
            println!("rustbrave {}", env!("CARGO_PKG_VERSION"));
            0
        }
        [arg] if arg == "--help" => {
            print!("{HELP}");
            0
        }
        [cmd, rest @ ..] if cmd == "resolve" => {
            let text = rest.join(" ");
            if text.trim().is_empty() {
                eprintln!("rustbrave resolve: empty address");
                2
            } else {
                let settings = store::Settings::load_default();
                let engine = core::engine_or_google(&settings.search_engine);
                println!("{}", core::resolve_address_with_engine(&text, engine));
                0
            }
        }
        [cmd, rest @ ..] if cmd == "blocked" && rest.is_empty() => {
            eprintln!("rustbrave blocked: missing URL");
            2
        }
        [cmd, rest @ ..] if cmd == "blocked" => {
            let url = rest.join(" ");
            let settings = store::Settings::load_default();
            let engine = lists::load_engine();
            match core::blocked_governed(
                &url,
                &engine,
                store::blocker_of(&settings),
                &settings.shields_off,
                Some(&url),
                "other",
            ) {
                Ok(true) => {
                    println!("blocked");
                    0
                }
                Ok(false) => {
                    println!("allowed");
                    0
                }
                Err(()) => {
                    eprintln!("rustbrave blocked: invalid URL: {url}");
                    2
                }
            }
        }
        [cmd, rest @ ..] if cmd == "lists" && rest.is_empty() => {
            let summaries = lists::summaries();
            if summaries.is_empty() {
                println!("no lists");
            } else {
                for list in summaries {
                    match list.counts {
                        Ok(counts) => println!("{}: {}", list.name, counts_text(counts)),
                        Err(()) => println!("{}: unreadable", list.name),
                    }
                }
            }
            0
        }
        [cmd, rest @ ..] if cmd == "list-add" => {
            let Some(path) = rest.first() else {
                eprintln!("rustbrave list-add: missing path");
                return 2;
            };
            match lists::add(std::path::Path::new(path)) {
                Ok((name, counts)) => {
                    println!("added {name}: {}", counts_text(counts));
                    0
                }
                Err(lists::AddError::CannotRead(path)) => {
                    eprintln!("rustbrave list-add: cannot read: {path}");
                    2
                }
                Err(lists::AddError::InvalidName(name)) => {
                    eprintln!("rustbrave list-add: invalid list name: {name}");
                    2
                }
                Err(lists::AddError::CannotWrite(name)) => {
                    eprintln!("rustbrave list-add: cannot write: {name}");
                    2
                }
            }
        }
        [cmd, rest @ ..] if cmd == "list-remove" => {
            let Some(name) = rest.first() else {
                eprintln!("rustbrave list-remove: missing name");
                return 2;
            };
            match lists::remove(name) {
                Ok(()) => {
                    println!("removed {name}");
                    0
                }
                Err(lists::RemoveError::Unknown) => {
                    eprintln!("rustbrave list-remove: unknown list: {name}");
                    2
                }
                Err(lists::RemoveError::CannotRemove(name)) => {
                    eprintln!("rustbrave list-remove: cannot remove: {name}");
                    2
                }
            }
        }
        [cmd, rest @ ..] if cmd == "search-url" => match rest.split_first() {
            None => {
                eprintln!("rustbrave search-url: missing engine");
                2
            }
            Some((engine_name, parts)) => match core::SearchEngine::parse(engine_name) {
                None => {
                    eprintln!("rustbrave search-url: unknown engine: {engine_name}");
                    2
                }
                Some(engine) => {
                    let text = parts.join(" ");
                    if text.trim().is_empty() {
                        eprintln!("rustbrave search-url: missing text");
                        2
                    } else {
                        println!("{}", core::search_url(engine, text.trim()));
                        0
                    }
                }
            },
        },
        [cmd, rest @ ..] if cmd == "suggest" => {
            let text = rest.join(" ");
            let store = store::Store::load_default();
            for s in core::suggestions(&store.bookmarks, &store.history, &text, 8) {
                println!("{}\t{}\t{}", s.url, s.title, s.kind.as_str());
            }
            0
        }
        [cmd, rest @ ..] if cmd == "download-name" => match rest.split_first() {
            Some((url, parts)) if !url.trim().is_empty() => {
                let joined = parts.join(" ");
                let filename = (!parts.is_empty()).then_some(joined.as_str());
                println!("{}", core::download_name(url, filename));
                0
            }
            _ => {
                eprintln!("rustbrave download-name: missing URL");
                2
            }
        },
        [cmd, rest @ ..] if cmd == "theme" => match rest.first().map(String::as_str) {
            None => {
                let settings = store::Settings::load_default();
                println!("{}", store::theme_of(&settings));
                0
            }
            Some(raw) => {
                let theme = raw.to_lowercase();
                if !matches!(theme.as_str(), "light" | "dark" | "system") {
                    eprintln!(
                        "rustbrave theme: unknown theme '{raw}' (use light, dark, or system)"
                    );
                    2
                } else {
                    let mut settings = store::Settings::load_default();
                    settings.theme = theme;
                    let _ = settings.save_default();
                    println!("rustbrave theme: set to {}", settings.theme);
                    0
                }
            }
        },
        [cmd, rest @ ..] if cmd == "blocker" => match rest.first().map(String::as_str) {
            None => {
                let settings = store::Settings::load_default();
                println!(
                    "{}",
                    if store::blocker_of(&settings) {
                        "on"
                    } else {
                        "off"
                    }
                );
                0
            }
            Some(raw) => {
                let value = raw.to_lowercase();
                if !matches!(value.as_str(), "on" | "off") {
                    eprintln!("rustbrave blocker: unknown value '{raw}' (use on or off)");
                    2
                } else {
                    let mut settings = store::Settings::load_default();
                    settings.blocker = value;
                    let _ = settings.save_default();
                    println!("rustbrave blocker: set to {}", settings.blocker);
                    0
                }
            }
        },
        [cmd, rest @ ..] if cmd == "shields" => match rest.split_first() {
            None => {
                eprintln!("rustbrave shields: missing url");
                2
            }
            Some((input, parts)) => {
                let host = favicon::keyed_host(input);
                if host.is_empty() {
                    eprintln!("rustbrave shields: invalid url '{input}'");
                    2
                } else {
                    match parts.first().map(String::as_str) {
                        None => {
                            let settings = store::Settings::load_default();
                            println!(
                                "{}",
                                if store::shields_is_down(&settings, &host) {
                                    "down"
                                } else {
                                    "up"
                                }
                            );
                            0
                        }
                        Some(raw) => {
                            let value = raw.to_lowercase();
                            if !matches!(value.as_str(), "up" | "down") {
                                eprintln!(
                                    "rustbrave shields: unknown value '{raw}' (use up or down)"
                                );
                                2
                            } else {
                                let mut settings = store::Settings::load_default();
                                if value == "down" {
                                    if !settings.shields_off.contains(&host) {
                                        settings.shields_off.push(host.clone());
                                    }
                                } else {
                                    settings.shields_off.retain(|h| h != &host);
                                }
                                let _ = settings.save_default();
                                println!("rustbrave shields: {host} set to {value}");
                                0
                            }
                        }
                    }
                }
            }
        },
        [cmd, rest @ ..] if cmd == "tile" => {
            let Some(host) = rest.first() else {
                eprintln!("rustbrave tile: missing host");
                return 2;
            };
            if host.trim().is_empty() {
                eprintln!("rustbrave tile: missing host");
                return 2;
            }
            let (letter, color) = favicon::tile_for(host);
            println!("{letter} {color}");
            0
        }
        [cmd, rest @ ..] if cmd == "favicon-path" => {
            let Some(url) = rest.first() else {
                eprintln!("rustbrave favicon-path: missing URL");
                return 2;
            };
            if url.trim().is_empty() {
                eprintln!("rustbrave favicon-path: missing URL");
                return 2;
            }
            let host = favicon::keyed_host(url);
            if host.is_empty() {
                eprintln!("rustbrave favicon-path: not cached for {url}");
                return 2;
            }
            match favicon::cached_file(&host) {
                Some(path) => {
                    let name = path
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    println!("cached {name}");
                    0
                }
                None => {
                    eprintln!("rustbrave favicon-path: not cached for {host}");
                    2
                }
            }
        }
        [other, ..] => {
            eprintln!("rustbrave: unknown argument: {other}");
            2
        }
    }
}

fn counts_text(counts: core::RuleCounts) -> String {
    let noun = if counts.rules == 1 { "rule" } else { "rules" };
    format!("{} {noun}, {} skipped", counts.rules, counts.skipped)
}
