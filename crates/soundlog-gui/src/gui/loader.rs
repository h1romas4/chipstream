use super::ast::{build_raw_binary_nodes, source_node_to_ast};
use super::{AstBuildMessage, AstNode};
use crate::sourcemap::{MdxAdapter, PdxAdapter, S98Adapter, SourceAdapter, VgmAdapter, XgmAdapter};
use std::cmp;
use std::path::Path;
use std::sync::mpsc;
use std::thread;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InputFormat {
    Auto,
    Pdx,
    S98,
    Xgm,
}

fn s98_root_nodes(data: &[u8], document: &soundlog::s98::S98Document) -> Vec<AstNode> {
    let mut nodes = vec![source_node_to_ast(S98Adapter::header_node(document, data))];
    let total_commands = document.commands.len();
    let bucket_size = 1000usize;
    let mut buckets = Vec::new();
    let mut start = 0usize;
    while start < total_commands {
        let end = start.saturating_add(bucket_size).min(total_commands);
        buckets.push(
            AstNode::new(
                format!("[{start}..{end}]"),
                format!("{} commands", end - start),
            )
            .with_lazy_range(start, end - start)
            .with_lazy_s98_commands(),
        );
        start = end;
    }
    nodes.push(
        AstNode::new("Commands", format!("{total_commands} commands")).with_children(buckets),
    );
    nodes
}

fn xgm_root_nodes(data: &[u8], document: &soundlog::xgm::XgmDocument) -> Vec<AstNode> {
    let mut nodes = vec![source_node_to_ast(XgmAdapter::header_node(document, data))];
    if let Some(sample_bank) = XgmAdapter::sample_bank_node(document) {
        nodes.push(source_node_to_ast(sample_bank));
    }
    for (track_index, track) in document.tracks.iter().enumerate() {
        match XgmAdapter::track_node(document, track_index, data) {
            Ok(node) => {
                let mut node = source_node_to_ast(node);
                node.lazy_count = Some(track.commands.len());
                node.lazy_start = Some(0);
                node.lazy_xgm_track = Some(track_index);
                nodes.push(node);
            }
            Err(error) => {
                return build_raw_binary_nodes(data, &format!("XGM: {error}"));
            }
        }
    }
    nodes
}

impl InputFormat {
    pub(crate) fn from_file_name(file_name: Option<&str>) -> Self {
        file_name.map_or(Self::Auto, |name| Self::from_path(Path::new(name)))
    }

    pub(crate) fn from_path(path: &Path) -> Self {
        if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pdx"))
        {
            Self::Pdx
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("s98"))
        {
            Self::S98
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("xgm") || extension.eq_ignore_ascii_case("xgz")
            })
        {
            Self::Xgm
        } else {
            Self::Auto
        }
    }
}

pub(crate) fn spawn_initial_parse(
    data: Vec<u8>,
    generation: u64,
    tx: mpsc::Sender<AstBuildMessage>,
    input_format: InputFormat,
) {
    thread::spawn(move || {
        if input_format == InputFormat::Pdx {
            let nodes = match PdxAdapter::parse(&data) {
                Ok(document) => vec![source_node_to_ast(PdxAdapter::root_node(&document))],
                Err(error) => build_raw_binary_nodes(&data, &format!("PDX: {error}")),
            };
            let _ = tx.send(AstBuildMessage::Full { generation, nodes });
            return;
        }
        if input_format == InputFormat::S98 {
            let nodes = match S98Adapter::parse(&data) {
                Ok(document) => s98_root_nodes(&data, &document),
                Err(error) => build_raw_binary_nodes(&data, &format!("S98: {error}")),
            };
            let _ = tx.send(AstBuildMessage::Full { generation, nodes });
            return;
        }
        if input_format == InputFormat::Xgm {
            let nodes = match XgmAdapter::parse(&data) {
                Ok(document) => xgm_root_nodes(&data, &document),
                Err(error) => build_raw_binary_nodes(&data, &format!("XGM: {error}")),
            };
            let _ = tx.send(AstBuildMessage::Full { generation, nodes });
            return;
        }

        match parse_with_adapter::<VgmAdapter>(&data) {
            Ok(document) => {
                let mut nodes = vec![source_node_to_ast(VgmAdapter::header_node(&document))];
                let total_commands = document.commands.len();
                let bucket_size = 1000usize;
                let mut buckets = Vec::new();
                let mut start = 0usize;
                while start < total_commands {
                    let end = cmp::min(start + bucket_size, total_commands);
                    buckets.push(
                        AstNode::new(
                            format!("[{start}..{end}]"),
                            format!("{} commands", end - start),
                        )
                        .with_lazy_range(start, end - start),
                    );
                    start = end;
                }
                nodes.push(
                    AstNode::new("Commands", format!("{total_commands} commands"))
                        .with_children(buckets),
                );
                if let Some(gd3_node) = VgmAdapter::gd3_node(&document).map(source_node_to_ast) {
                    nodes.push(gd3_node);
                }
                let rebuilt_bytes = match canonical_bytes_with_adapter::<VgmAdapter>(&document) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        let _ = tx.send(AstBuildMessage::Error {
                            generation,
                            message: format!("{error:?}"),
                        });
                        return;
                    }
                };
                let diffs = compute_diff_ranges(&data, &rebuilt_bytes);
                let _ = tx.send(AstBuildMessage::Full { generation, nodes });
                let _ = tx.send(AstBuildMessage::Diff {
                    generation,
                    diffs,
                    rebuilt_bytes,
                });
            }
            Err(vgm_error) => match MdxAdapter::parse(&data) {
                Ok(document) => {
                    let space = MdxAdapter::coordinate_space(&data);
                    let mut nodes = vec![source_node_to_ast(MdxAdapter::header_node(
                        &document, space,
                    ))];
                    if let Some(tone_node) = MdxAdapter::tone_node(&document, space) {
                        nodes.push(source_node_to_ast(tone_node));
                    }
                    nodes.extend(
                        document
                            .tracks
                            .iter()
                            .enumerate()
                            .filter(|(_, commands)| !commands.is_empty())
                            .map(|(track, commands)| {
                                AstNode::new(
                                    format!("Track {track}"),
                                    format!("{} commands", commands.len()),
                                )
                                .with_lazy_range(0, commands.len())
                                .with_lazy_track(track)
                            }),
                    );
                    let _ = tx.send(AstBuildMessage::Full { generation, nodes });
                }
                Err(mdx_error) => match S98Adapter::parse(&data) {
                    Ok(document) => {
                        let nodes = s98_root_nodes(&data, &document);
                        let _ = tx.send(AstBuildMessage::Full { generation, nodes });
                    }
                    Err(s98_error) => match XgmAdapter::parse(&data) {
                        Ok(document) => {
                            let nodes = xgm_root_nodes(&data, &document);
                            let _ = tx.send(AstBuildMessage::Full { generation, nodes });
                        }
                        Err(xgm_error) => {
                            let parse_error = format!(
                                "VGM: {vgm_error:?}; MDX: {mdx_error:?}; S98: {s98_error}; XGM: {xgm_error}"
                            );
                            let _ = tx.send(AstBuildMessage::Full {
                                generation,
                                nodes: build_raw_binary_nodes(&data, &parse_error),
                            });
                        }
                    },
                },
            },
        }
    });
}

pub(crate) fn compute_diff_ranges(original: &[u8], rebuilt: &[u8]) -> Vec<(usize, usize)> {
    let max_len = original.len().max(rebuilt.len());
    let mut diffs = Vec::new();
    let mut diff_start = None;
    for index in 0..max_len {
        let differs = original.get(index) != rebuilt.get(index);
        match (diff_start, differs) {
            (None, true) => diff_start = Some(index),
            (Some(start), false) => {
                diffs.push((start, index - 1));
                diff_start = None;
            }
            _ => {}
        }
    }
    if let Some(start) = diff_start {
        diffs.push((start, max_len - 1));
    }
    diffs
}

pub(crate) struct ChildParseRequest {
    pub(crate) data: Vec<u8>,
    pub(crate) generation: u64,
    pub(crate) tx: mpsc::Sender<AstBuildMessage>,
    pub(crate) path: Vec<usize>,
    pub(crate) relative_start: usize,
    pub(crate) absolute_start: usize,
    pub(crate) count: usize,
    pub(crate) mdx_track: Option<usize>,
    pub(crate) s98_commands: bool,
    pub(crate) xgm_track: Option<usize>,
}

pub(crate) fn spawn_children_parse(request: ChildParseRequest) {
    let ChildParseRequest {
        data,
        generation,
        tx,
        path,
        relative_start,
        absolute_start,
        count,
        mdx_track,
        s98_commands,
        xgm_track,
    } = request;
    thread::spawn(move || {
        if let Some(track) = xgm_track {
            match XgmAdapter::parse(&data) {
                Ok(document) => {
                    let total = document
                        .tracks
                        .get(track)
                        .map_or(0, |track| track.commands.len());
                    let nodes = if absolute_start >= total {
                        Vec::new()
                    } else {
                        let end = cmp::min(absolute_start.saturating_add(count), total);
                        match XgmAdapter::track_command_nodes(
                            &document,
                            &data,
                            track,
                            absolute_start,
                            end - absolute_start,
                        ) {
                            Ok(nodes) => nodes.into_iter().map(source_node_to_ast).collect(),
                            Err(error) => {
                                let _ = tx.send(AstBuildMessage::Error {
                                    generation,
                                    message: format!("{error:?}"),
                                });
                                return;
                            }
                        }
                    };
                    let _ = tx.send(AstBuildMessage::Partial {
                        generation,
                        path,
                        start: relative_start,
                        nodes,
                    });
                }
                Err(error) => {
                    let _ = tx.send(AstBuildMessage::Error {
                        generation,
                        message: format!("{error:?}"),
                    });
                }
            }
            return;
        }
        if s98_commands {
            match S98Adapter::parse(&data) {
                Ok(document) => {
                    let total = document.commands.len();
                    let nodes = if absolute_start >= total {
                        Vec::new()
                    } else {
                        let end = cmp::min(absolute_start.saturating_add(count), total);
                        match S98Adapter::command_nodes(
                            &document,
                            &data,
                            absolute_start,
                            end - absolute_start,
                        ) {
                            Ok(nodes) => nodes.into_iter().map(source_node_to_ast).collect(),
                            Err(error) => {
                                let _ = tx.send(AstBuildMessage::Error {
                                    generation,
                                    message: format!("{error:?}"),
                                });
                                return;
                            }
                        }
                    };
                    let _ = tx.send(AstBuildMessage::Partial {
                        generation,
                        path,
                        start: relative_start,
                        nodes,
                    });
                }
                Err(error) => {
                    let _ = tx.send(AstBuildMessage::Error {
                        generation,
                        message: format!("{error:?}"),
                    });
                }
            }
            return;
        }
        if let Some(track) = mdx_track {
            match parse_with_adapter::<MdxAdapter>(&data) {
                Ok(document) => {
                    let total = document.tracks.get(track).map_or(0, Vec::len);
                    let nodes = if absolute_start >= total {
                        Vec::new()
                    } else {
                        let end = cmp::min(absolute_start + count, total);
                        let track_nodes = match MdxAdapter::track_nodes_in_space(
                            &document,
                            track,
                            MdxAdapter::coordinate_space(&data),
                        ) {
                            Ok(nodes) => nodes,
                            Err(error) => {
                                let _ = tx.send(AstBuildMessage::Error {
                                    generation,
                                    message: format!("{error:?}"),
                                });
                                return;
                            }
                        };
                        track_nodes[absolute_start..end]
                            .iter()
                            .cloned()
                            .map(source_node_to_ast)
                            .collect()
                    };
                    let _ = tx.send(AstBuildMessage::Partial {
                        generation,
                        path,
                        start: relative_start,
                        nodes,
                    });
                }
                Err(error) => {
                    let _ = tx.send(AstBuildMessage::Error {
                        generation,
                        message: format!("{error:?}"),
                    });
                }
            }
            return;
        }

        match parse_with_adapter::<VgmAdapter>(&data) {
            Ok(document) => {
                let total = document.commands.len();
                if absolute_start >= total {
                    let _ = tx.send(AstBuildMessage::Partial {
                        generation,
                        path,
                        start: relative_start,
                        nodes: Vec::new(),
                    });
                    return;
                }
                let end = cmp::min(absolute_start + count, total);
                let nodes =
                    VgmAdapter::command_nodes(&document, absolute_start, end - absolute_start)
                        .into_iter()
                        .map(source_node_to_ast)
                        .collect();
                let _ = tx.send(AstBuildMessage::Partial {
                    generation,
                    path,
                    start: relative_start,
                    nodes,
                });
            }
            Err(error) => {
                let _ = tx.send(AstBuildMessage::Error {
                    generation,
                    message: format!("{error:?}"),
                });
            }
        }
    });
}

fn parse_with_adapter<A: SourceAdapter>(bytes: &[u8]) -> anyhow::Result<A::Document> {
    A::parse(bytes)
}

fn canonical_bytes_with_adapter<A: SourceAdapter>(
    document: &A::Document,
) -> anyhow::Result<Vec<u8>> {
    A::canonical_bytes(document)
}

#[cfg(test)]
mod tests {
    use super::{ChildParseRequest, InputFormat, spawn_children_parse, spawn_initial_parse};
    use crate::gui::AstBuildMessage;
    use soundlog::VgmBuilder;
    use soundlog::mdx::command::MdxRest;
    use soundlog::mdx::document::MdxBuilder;
    use soundlog::mdx::pdx::PdxBuilder;
    use soundlog::s98::{
        S98Builder, S98Command, S98Device, S98DeviceType, S98Header, S98Port, S98Version,
    };
    use soundlog::vgm::command::WaitSamples;
    use soundlog::xgm::{XgmBuilder, XgmCommand, XgmTiming, XgmTrack};
    use std::path::Path;
    use std::sync::mpsc;
    use std::time::Duration;

    fn sample_vgm_bytes() -> Vec<u8> {
        let mut builder = VgmBuilder::new();
        builder.add_vgm_command(WaitSamples(735));
        let document = builder.finalize();
        (&document).try_into().unwrap()
    }

    fn sample_mdx_bytes() -> Vec<u8> {
        let mut builder = MdxBuilder::new();
        builder.add_mdx_command(0, MdxRest::new(12).unwrap());
        builder.finalize().unwrap().to_bytes().unwrap()
    }

    fn sample_pdx_bytes() -> Vec<u8> {
        let mut builder = PdxBuilder::new();
        builder.set_sample(0, 0, b"PCM1".to_vec()).unwrap();
        builder.finalize().to_bytes()
    }

    fn sample_s98_bytes() -> Vec<u8> {
        let mut header = S98Header::new(S98Version::V3);
        header
            .devices
            .push(S98Device::new(S98DeviceType::Ym2151, 4_000_000));
        let mut builder = S98Builder::new(header);
        builder
            .push(S98Command::Write {
                device: 0,
                port: S98Port::Normal,
                register: 0x08,
                value: 0x78,
            })
            .push(S98Command::Wait(1));
        builder.finalize().unwrap().to_bytes().unwrap()
    }

    fn sample_xgm_bytes() -> Vec<u8> {
        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        builder
            .set_sample(1, &[0; 256])
            .unwrap()
            .add_track(XgmTrack {
                commands: vec![XgmCommand::Frame, XgmCommand::End],
                gd3: None,
            })
            .add_track(XgmTrack {
                commands: vec![XgmCommand::Psg(vec![0x90]), XgmCommand::End],
                gd3: None,
            });
        builder.finalize().unwrap().to_bytes().unwrap()
    }

    fn receive_message(receiver: mpsc::Receiver<AstBuildMessage>) -> AstBuildMessage {
        receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("lazy worker did not send a message")
    }

    #[test]
    fn input_format_detects_pdx_extension_case_insensitively() {
        assert_eq!(
            InputFormat::from_path(Path::new("music.PDX")),
            InputFormat::Pdx
        );
        assert_eq!(
            InputFormat::from_path(Path::new("music.mdx")),
            InputFormat::Auto
        );
        assert_eq!(
            InputFormat::from_file_name(Some("sample.pdx")),
            InputFormat::Pdx
        );
        assert_eq!(
            InputFormat::from_file_name(Some("sample.S98")),
            InputFormat::S98
        );
        assert_eq!(
            InputFormat::from_file_name(Some("sample.XGZ")),
            InputFormat::Xgm
        );
        assert_eq!(InputFormat::from_file_name(None), InputFormat::Auto);
    }

    #[test]
    fn pdx_worker_emits_source_tree_nodes() {
        let (tx, rx) = mpsc::channel();
        spawn_initial_parse(sample_pdx_bytes(), 15, tx, InputFormat::Pdx);

        match receive_message(rx) {
            AstBuildMessage::Full { generation, nodes } => {
                assert_eq!(generation, 15);
                assert_eq!(nodes.len(), 1);
                assert_eq!(nodes[0].title, "PDX");
                assert_eq!(nodes[0].children[0].title, "Bank 0");
                assert_eq!(nodes[0].children[0].children[0].title, "Note 0");
            }
            AstBuildMessage::Error { message, .. } => panic!("unexpected worker error: {message}"),
            _ => panic!("expected a Full message"),
        }
    }

    #[test]
    fn s98_worker_emits_lazy_command_tree_and_source_ranges() {
        let bytes = sample_s98_bytes();
        let (tx, rx) = mpsc::channel();
        spawn_initial_parse(bytes.clone(), 17, tx, InputFormat::S98);
        let nodes = match receive_message(rx) {
            AstBuildMessage::Full { nodes, .. } => nodes,
            AstBuildMessage::Error { message, .. } => panic!("unexpected worker error: {message}"),
            _ => panic!("expected a Full message"),
        };
        assert_eq!(nodes[0].title, "S98 Header");
        assert_eq!(nodes[1].title, "Commands");
        assert_eq!(nodes[1].children[0].lazy_s98_commands, true);

        let (tx, rx) = mpsc::channel();
        spawn_children_parse(ChildParseRequest {
            data: bytes,
            generation: 18,
            tx,
            path: vec![1, 0],
            relative_start: 0,
            absolute_start: 0,
            count: 2,
            mdx_track: None,
            s98_commands: true,
            xgm_track: None,
        });
        match receive_message(rx) {
            AstBuildMessage::Partial { nodes, .. } => {
                assert_eq!(nodes.len(), 2);
                assert!(nodes[0].title.contains("Write"));
                assert!(nodes[0].byte_range.is_some());
            }
            AstBuildMessage::Error { message, .. } => panic!("unexpected worker error: {message}"),
            _ => panic!("expected a Partial message"),
        }
    }

    #[test]
    fn xgm_worker_emits_lazy_tracks_and_source_ranges() {
        let bytes = sample_xgm_bytes();
        let (tx, rx) = mpsc::channel();
        spawn_initial_parse(bytes.clone(), 19, tx, InputFormat::Xgm);
        let nodes = match receive_message(rx) {
            AstBuildMessage::Full { nodes, .. } => nodes,
            AstBuildMessage::Error { message, .. } => panic!("unexpected worker error: {message}"),
            _ => panic!("expected a Full message"),
        };
        assert_eq!(nodes[0].title, "XGM Header");
        assert_eq!(nodes[1].title, "Sample data");
        assert_eq!(nodes[2].title, "Track 0");
        assert_eq!(nodes[3].title, "Track 1");
        assert_eq!(nodes[3].lazy_xgm_track, Some(1));

        let (tx, rx) = mpsc::channel();
        spawn_children_parse(ChildParseRequest {
            data: bytes,
            generation: 20,
            tx,
            path: vec![3],
            relative_start: 0,
            absolute_start: 0,
            count: 2,
            mdx_track: None,
            s98_commands: false,
            xgm_track: Some(1),
        });
        match receive_message(rx) {
            AstBuildMessage::Partial { nodes, .. } => {
                assert_eq!(nodes.len(), 2);
                assert!(nodes[0].title.contains("Psg"));
                assert!(nodes[0].byte_range.is_some());
            }
            AstBuildMessage::Error { message, .. } => panic!("unexpected worker error: {message}"),
            _ => panic!("expected a Partial message"),
        }
    }

    #[test]
    fn pdx_worker_emits_source_tree_for_compressed_input() {
        let mut builder = PdxBuilder::new();
        builder.set_sample(0, 0, b"PCM1".to_vec()).unwrap();
        builder.set_lz_compressed(true);
        let (tx, rx) = mpsc::channel();
        spawn_initial_parse(builder.finalize().to_bytes(), 16, tx, InputFormat::Pdx);

        match receive_message(rx) {
            AstBuildMessage::Full { nodes, .. } => {
                assert_eq!(nodes[0].title, "PDX");
                assert_eq!(nodes[0].children[0].title, "Bank 0");
                assert_eq!(nodes[0].children[0].children[0].title, "Note 0");
                assert_eq!(
                    nodes[0].mapped_range.unwrap().space,
                    crate::sourcemap::ByteCoordinateSpace::Logical
                );
                assert!(nodes[0].byte_range.is_none());
            }
            AstBuildMessage::Error { message, .. } => panic!("unexpected worker error: {message}"),
            _ => panic!("expected a Full message"),
        }
    }

    #[test]
    fn vgm_worker_emits_command_nodes_with_generation_and_path() {
        let (tx, rx) = mpsc::channel();
        spawn_children_parse(ChildParseRequest {
            data: sample_vgm_bytes(),
            generation: 11,
            tx,
            path: vec![1, 0],
            relative_start: 3,
            absolute_start: 0,
            count: 1,
            mdx_track: None,
            s98_commands: false,
            xgm_track: None,
        });

        match receive_message(rx) {
            AstBuildMessage::Partial {
                generation,
                path,
                start,
                nodes,
            } => {
                assert_eq!(generation, 11);
                assert_eq!(path, vec![1, 0]);
                assert_eq!(start, 3);
                assert_eq!(nodes.len(), 1);
                assert!(nodes[0].title.contains("Wait"));
                assert!(nodes[0].byte_range.is_some());
            }
            AstBuildMessage::Error { message, .. } => panic!("unexpected worker error: {message}"),
            _ => panic!("expected a Partial message"),
        }
    }

    #[test]
    fn mdx_worker_emits_track_nodes_with_generation_and_path() {
        let (tx, rx) = mpsc::channel();
        spawn_children_parse(ChildParseRequest {
            data: sample_mdx_bytes(),
            generation: 12,
            tx,
            path: vec![2],
            relative_start: 0,
            absolute_start: 0,
            count: 1,
            mdx_track: Some(0),
            s98_commands: false,
            xgm_track: None,
        });

        match receive_message(rx) {
            AstBuildMessage::Partial {
                generation,
                path,
                nodes,
                ..
            } => {
                assert_eq!(generation, 12);
                assert_eq!(path, vec![2]);
                assert_eq!(nodes.len(), 1);
                assert!(nodes[0].title.contains("Rest"));
                assert!(nodes[0].byte_range.is_some());
            }
            AstBuildMessage::Error { message, .. } => panic!("unexpected worker error: {message}"),
            _ => panic!("expected a Partial message"),
        }
    }

    #[test]
    fn worker_returns_empty_partial_for_out_of_range_start() {
        let (tx, rx) = mpsc::channel();
        spawn_children_parse(ChildParseRequest {
            data: sample_vgm_bytes(),
            generation: 13,
            tx,
            path: vec![1],
            relative_start: 7,
            absolute_start: usize::MAX,
            count: 4,
            mdx_track: None,
            s98_commands: false,
            xgm_track: None,
        });

        match receive_message(rx) {
            AstBuildMessage::Partial {
                generation,
                path,
                start,
                nodes,
            } => {
                assert_eq!(generation, 13);
                assert_eq!(path, vec![1]);
                assert_eq!(start, 7);
                assert!(nodes.is_empty());
            }
            _ => panic!("expected an empty Partial message"),
        }
    }

    #[test]
    fn worker_emits_error_for_unparseable_data() {
        let (tx, rx) = mpsc::channel();
        spawn_children_parse(ChildParseRequest {
            data: vec![0, 1, 2],
            generation: 14,
            tx,
            path: vec![0],
            relative_start: 0,
            absolute_start: 0,
            count: 1,
            mdx_track: None,
            s98_commands: false,
            xgm_track: None,
        });

        match receive_message(rx) {
            AstBuildMessage::Error {
                generation,
                message,
            } => {
                assert_eq!(generation, 14);
                assert!(!message.is_empty());
            }
            _ => panic!("expected an Error message"),
        }
    }
}
