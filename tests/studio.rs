use std::io::Cursor;

use futures_util::StreamExt;
use remarkable_ink::{CanvasProfile, Orientation};
use remarkable_studio::cli::{Cli, Command, OrientationArg, ProfileArg, run_cli};
use remarkable_studio::{
    BrushState, GridSpace, McpHandler, PaintRequest, StudioRenderer, StudioSession, StudioState,
    ViewMode, ViewOptions, compile_dsl, probe_live_server, remote_paint, remote_undo_redo,
    run_mcp_stdio, spawn_server,
};
use serde_json::json;
use tempfile::TempDir;

#[test]
fn dsl_compiles_all_primitives_inline_overrides_and_errors() {
    let space = GridSpace::new(CanvasProfile::PaperPro, Orientation::Portrait);
    let init = BrushState::default();
    let script = r#"
        // comment line
        # also a comment
        # Base 3D-lit oval comment with hex letters in word
        use paintbrush #c8964e w=18 t=0.25 p=0.92 layer=sky
        grad 0,0 1000,400 #6c866c #c4c694 angle=5 rows=6
        oval 500,320 120,160 #7a4f25 #e6c278 rot=-6 soft=0.8
        oval 220,320 40,40 #7a4f25 #e6c278 soft=0.2
        poly 100,600 900,600 900,1100 100,1100 #2a1e20 #161014 angle=12
        glaze #e2bc70 w=24 p=0.45 380,250 460,235 540,255
        blob w=14 350,600 450,560 550,600 520,720 380,720 #e8c040 #c89020 outline=#181818 ow=5
        blob w=14 200,600 260,570 300,640 240,690 #80b0d0 outline=black
        blob w=14 600,600 660,570 700,640 640,690 #d08080
        hatch pencil black w=4 p=0.65 150,750 350,750 350,900 150,900 spacing=12 angle=-35 cross=35
        layer detail
        s calligraphy #3c2010 w=6 t=0.15 p=0.95 400,260 450,245 500,262
        l fineliner red w=3 420,280 480,280
        dot #fff0c8 r=3 440,255
        arc blue w=4 500,500 80 0,180
        s pencil black 100,100 150,120; s mech gray 160,100 200,120
        s ballpoint white 210,100 240,120; s marker yellow 250,100 280,120
        s highlighter green 290,100 320,120; s shader pink 330,100 360,120
        s eraser cyan 370,100 400,120; s #abc magenta 410,100 440,120
        s #11223380 450,100 480,120
        layer detail hide
        layer detail show
        layer sky bottom
        layer detail top
        layer sky clear
    "#;

    let batch = compile_dsl(script, space, &init, 42).unwrap();
    assert!(batch.strokes.len() > 30);
    assert!(batch.bounds.is_some());
    assert_eq!(batch.final_state.layer, "detail");
    assert!(batch.directives.len() >= 6);

    // Inline undo/redo parsing
    let undo_b = compile_dsl("undo 2", space, &init, 1).unwrap();
    assert_eq!(undo_b.undo_steps, 2);
    let redo_b = compile_dsl("redo", space, &init, 1).unwrap();
    assert_eq!(redo_b.redo_steps, 1);

    // Syntax error coverage
    for bad in [
        "bogus 10,10 20,20",
        "s 10,10",
        "use w=0",
        "use w=nan",
        "use layer=",
        "use #12",
        "use #zzzzzz",
        "use #zzz",
        "use unknown_tok",
        "layer",
        "layer main explode",
        "undo nope",
        "redo nope",
        "dot",
        "arc 10,10",
        "arc 10,10 0,90",
        "arc 10,10 -5 0,90",
        "grad 10,10",
        "grad 0,0 100,100 rows=bad",
        "oval 10,10",
        "oval 10,10 0,0",
        "poly 10,10 20,20",
        "glaze 10,10",
        "blob 10,10 20,20",
        "blob 10,10 20,20 30,40 outline=notacolor",
        "hatch 10,10 20,20",
    ] {
        assert!(
            compile_dsl(bad, space, &init, 1).is_err(),
            "expected error for: {bad}"
        );
    }
}

#[test]
fn session_journal_roundtrip_undo_redo_and_timelapse_render_and_eyedropper() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("canvas");

    let mut session = StudioSession::open_or_create(
        &dir,
        CanvasProfile::PaperPro,
        Orientation::Portrait,
        "Portrait Study",
    )
    .unwrap();
    assert_eq!(session.rev(), 0);

    // Paint sky and a vivid red circle in the center so eyedropper can verify exact color.
    let r1 = session
        .paint("use paintbrush w=48 layer=bg\ngrad 0,0 1000,1333 #206090 #206090")
        .unwrap();
    assert_eq!(r1.rev, 1);
    assert!(r1.compact_line().contains("rev=1"));

    let r2 = session
        .paint("layer fg\noval 500,600 180,180 #d03028 #d03028 w=36")
        .unwrap();
    assert_eq!(r2.rev, 2);

    // Undo and redo, then branch
    let u = session.undo(1).unwrap();
    assert_eq!(u.rev, 1);
    assert_eq!(session.status().max_redo, 1);
    let re = session.redo(1).unwrap();
    assert_eq!(re.rev, 2);

    // Reopen from append-only journal and verify deterministic replay.
    let reopened = StudioSession::open(&dir).unwrap();
    assert_eq!(reopened.rev(), 2);
    assert_eq!(reopened.history_summaries().len(), 3);
    assert_eq!(
        reopened.to_rm_bytes().unwrap(),
        session.to_rm_bytes().unwrap()
    );

    // Verify exported `.rm` parses cleanly in `rmscene`.
    let rm_bytes = reopened.to_rm_bytes().unwrap();
    let scene = rmscene::parse(&rm_bytes).unwrap();
    assert!(!scene.blocks.is_empty());

    // Render full, auto-cropped, explicit cropped, grid overlay, layer isolation, and rev=1 timelapse.
    let mut renderer = StudioRenderer::new();
    let full = renderer
        .render_view(
            &reopened,
            &ViewOptions {
                mode: ViewMode::Full,
                max_dim: 320,
                grid: true,
                rev: None,
                layer: None,
                ..ViewOptions::default()
            },
        )
        .unwrap();
    assert_eq!(&full.png[..8], b"\x89PNG\r\n\x1a\n");
    assert!(full.width <= 320 && full.height <= 320);

    let auto = renderer
        .render_view(
            &reopened,
            &ViewOptions {
                mode: ViewMode::Auto,
                max_dim: 256,
                grid: true,
                rev: Some(2),
                layer: Some("fg".to_string()),
                ..ViewOptions::default()
            },
        )
        .unwrap();
    assert_eq!(&auto.png[..8], b"\x89PNG\r\n\x1a\n");

    let rev1 = renderer
        .render_view(
            &reopened,
            &ViewOptions {
                mode: ViewMode::parse("crop:200,200,400,400").unwrap(),
                max_dim: 200,
                grid: false,
                rev: Some(1),
                layer: None,
                ..ViewOptions::default()
            },
        )
        .unwrap();
    assert_eq!(rev1.rev, 1);

    // Sight-size reference comparison (2-up and 3-up with grayscale + luminance diff heatmap)
    let ref_path = tmp.path().join("ref.png");
    std::fs::write(&ref_path, &full.png).unwrap();
    let cmp_2up = renderer
        .render_view(
            &reopened,
            &ViewOptions {
                mode: ViewMode::Full,
                max_dim: 240,
                grid: true,
                compare: Some(ref_path.clone()),
                grayscale: true,
                diff: false,
                ..ViewOptions::default()
            },
        )
        .unwrap();
    assert_eq!(&cmp_2up.png[..8], b"\x89PNG\r\n\x1a\n");
    assert!(cmp_2up.width > cmp_2up.height);
    assert!(cmp_2up.luma_mae.unwrap() < 40.0);

    let cmp_3up = renderer
        .render_view(
            &reopened,
            &ViewOptions {
                mode: ViewMode::parse("crop:100,100,500,500").unwrap(),
                max_dim: 180,
                grid: true,
                compare: Some(ref_path),
                grayscale: true,
                diff: true,
                ..ViewOptions::default()
            },
        )
        .unwrap();
    assert_eq!(&cmp_3up.png[..8], b"\x89PNG\r\n\x1a\n");
    assert!(cmp_3up.width > 3 * 160);
    assert!(cmp_3up.luma_mae.is_some());

    // Missing reference image returns an error
    assert!(
        renderer
            .render_view(
                &reopened,
                &ViewOptions {
                    compare: Some(tmp.path().join("missing.png")),
                    ..ViewOptions::default()
                },
            )
            .is_err()
    );

    // Eyedropper should see reddish pigment at (500, 600) and bluish pigment at (100, 100).
    let center_hex = renderer
        .sample_hex(&reopened, reopened.rev(), 500.0, 600.0)
        .unwrap();
    let corner_hex = renderer
        .sample_hex(&reopened, reopened.rev(), 100.0, 100.0)
        .unwrap();
    assert_ne!(center_hex, corner_hex);
    let r_center = u8::from_str_radix(&center_hex[1..3], 16).unwrap();
    let b_corner = u8::from_str_radix(&corner_hex[5..7], 16).unwrap();
    assert!(r_center > 150, "expected red center, got {center_hex}");
    assert!(b_corner > 100, "expected blue corner, got {corner_hex}");

    // ViewMode error checks
    assert!(ViewMode::parse("weird").is_err());
    assert!(ViewMode::parse("crop:1,2,0,10").is_err());
    assert!(ViewMode::parse("crop:1,2,3").is_err());
    assert!(reopened.to_rm_bytes_at(99).is_err());
}

#[tokio::test]
async fn live_server_http_websocket_and_remote_cli_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("live");
    let session = StudioSession::open_or_create(
        &dir,
        CanvasProfile::PaperPro,
        Orientation::Portrait,
        "Live Test",
    )
    .unwrap();

    let server = spawn_server(session, 0).await.unwrap();
    let url = server.url.clone();

    assert_eq!(probe_live_server(&dir).await.as_deref(), Some(url.as_str()));

    // Connect WebSocket listener to confirm real-time broadcast events.
    let ws_url = format!("{}/ws", url.replace("http://", "ws://"));
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();

    let client = reqwest::Client::new();
    let html = client.get(&url).send().await.unwrap().text().await.unwrap();
    assert!(html.contains("Play Timelapse"));

    // Paint via remote client with auto preview PNG returned inline.
    let paint_resp = remote_paint(
        &url,
        &PaintRequest {
            dsl: "use paintbrush #b85428 w=24\ns 200,300 500,260 800,340".to_string(),
            view: Some("auto".to_string()),
            grid: true,
            max_dim: Some(256),
        },
    )
    .await
    .unwrap();
    assert_eq!(paint_resp.receipt.rev, 1);
    assert!(paint_resp.png_base64.is_some());

    // Live WebSocket should immediately receive the paint event.
    let ws_msg = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(ws_msg.to_text().unwrap().contains("\"rev\":1"));

    // Check REST endpoints: status, history, sample, render, export, undo, redo.
    let status: serde_json::Value = client
        .get(format!("{url}/api/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["rev"], 1);

    let hist: serde_json::Value = client
        .get(format!("{url}/api/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hist.as_array().unwrap().len(), 2);

    let sample: serde_json::Value = client
        .get(format!("{url}/api/sample?x=500&y=260"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(sample["hex"].as_str().unwrap().starts_with('#'));

    // A sample can name the revision on screen, which during a replay is not the newest.
    let blank: serde_json::Value = client
        .get(format!("{url}/api/sample?x=500&y=260&rev=0"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(blank["hex"], sample["hex"]);
    let missing = client
        .get(format!("{url}/api/sample?x=500&y=260&rev=9"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::BAD_REQUEST);

    let png = client
        .get(format!(
            "{url}/api/render.png?mode=full&grid=true&max_dim=200"
        ))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");

    let rm = client
        .get(format!("{url}/api/export.rm"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(rmscene::parse(&rm).is_ok());

    let undone = remote_undo_redo(&url, "undo", 1).await.unwrap();
    assert_eq!(undone.receipt.rev, 0);
    let redone = remote_undo_redo(&url, "redo", 1).await.unwrap();
    assert_eq!(redone.receipt.rev, 1);

    // Exercise CLI talking to the running live server (`Paint` + `Undo` + `Redo` + `Status`).
    let out_png = tmp.path().join("cli-live.png");
    let cli_out = run_cli(Cli {
        session: dir.clone(),
        command: Command::Paint {
            dsl: Some("s #204080 w=14 300,500 700,500".to_string()),
            file: None,
            profile: ProfileArg::PaperPro,
            orientation: OrientationArg::Portrait,
            view: "full".to_string(),
            grid: false,
            max_dim: Some(192),
            out: Some(out_png.clone()),
        },
    })
    .await
    .unwrap();
    assert!(cli_out.contains("rev=2"));
    assert!(out_png.exists());

    let st_out = run_cli(Cli {
        session: dir.clone(),
        command: Command::Status { exact: false },
    })
    .await
    .unwrap();
    assert!(st_out.contains(&url));

    let _ = run_cli(Cli {
        session: dir.clone(),
        command: Command::Undo { count: 1 },
    })
    .await
    .unwrap();
    let _ = run_cli(Cli {
        session: dir.clone(),
        command: Command::Redo { count: 1 },
    })
    .await
    .unwrap();

    server.shutdown().await;
}

#[tokio::test]
async fn mcp_protocol_and_offline_cli_commands_work_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("mcp");
    let session = StudioSession::open_or_create(
        &dir,
        CanvasProfile::Remarkable2,
        Orientation::Landscape,
        "MCP Study",
    )
    .unwrap();
    let state = StudioState::new(session);
    let handler = McpHandler::new(state, Some("http://127.0.0.1:3845".to_string()));
    let export_path = tmp.path().join("out.rm");

    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
        json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "studio_paint",
                "arguments": {
                    "dsl": "use paintbrush #222222 w=16\ns 100,100 500,300 800,200",
                    "view": "auto",
                    "grid": true,
                    "max_dim": 200
                }
            }
        }),
        json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": { "name": "studio_view", "arguments": { "mode": "full", "max_dim": 200 } }
        }),
        json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": { "name": "studio_sample", "arguments": { "x": 500, "y": 300 } }
        }),
        json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": "studio_status", "arguments": {} }
        }),
        json!({
            "jsonrpc": "2.0", "id": 8, "method": "tools/call",
            "params": { "name": "studio_export", "arguments": { "output": export_path.to_str().unwrap() } }
        }),
        json!({
            "jsonrpc": "2.0", "id": 9, "method": "tools/call",
            "params": { "name": "studio_undo", "arguments": { "count": 1 } }
        }),
        json!({
            "jsonrpc": "2.0", "id": 10, "method": "tools/call",
            "params": { "name": "studio_redo", "arguments": { "count": 1 } }
        }),
        json!({
            "jsonrpc": "2.0", "id": 11, "method": "tools/call",
            "params": { "name": "unknown_tool", "arguments": {} }
        }),
        json!({"jsonrpc": "2.0", "id": 12, "method": "unknown/method"}),
    ];

    let mut input = String::new();
    for req in &requests {
        input.push_str(&req.to_string());
        input.push('\n');
    }
    input.push_str("{broken json\n");

    let mut out_buf = Vec::new();
    run_mcp_stdio(&handler, Cursor::new(input.as_bytes()), &mut out_buf)
        .await
        .unwrap();
    let lines: Vec<serde_json::Value> = String::from_utf8(out_buf)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // 12 requests with IDs + 1 parse error = 13 responses (notification skipped).
    assert_eq!(lines.len(), 13);
    assert_eq!(
        lines[0]["result"]["serverInfo"]["name"],
        "remarkable-studio"
    );
    assert_eq!(lines[2]["result"]["tools"].as_array().unwrap().len(), 7);
    assert_eq!(lines[3]["result"]["content"].as_array().unwrap().len(), 2);
    assert_eq!(lines[3]["result"]["content"][1]["type"], "image");
    assert!(
        lines[6]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("3845")
    );
    assert!(export_path.exists());
    assert!(lines[10]["error"].is_object());
    assert!(lines[11]["error"].is_object());
    assert_eq!(lines[12]["error"]["code"], -32700);

    // Exercise offline CLI path end-to-end (no live server).
    let off_dir = tmp.path().join("offline");
    let dsl_file = tmp.path().join("strokes.dsl");
    std::fs::write(
        &dsl_file,
        "use paintbrush #aa3322 w=20\noval 500,500 120,120 #aa3322 #f0c080",
    )
    .unwrap();
    let off_png = tmp.path().join("off.png");
    let off_rm = tmp.path().join("off.rm");

    run_cli(Cli {
        session: off_dir.clone(),
        command: Command::Paint {
            dsl: None,
            file: Some(dsl_file),
            profile: ProfileArg::PaperProMove,
            orientation: OrientationArg::Portrait,
            view: "full".to_string(),
            grid: true,
            max_dim: Some(200),
            out: Some(off_png.clone()),
        },
    })
    .await
    .unwrap();
    assert!(off_png.exists());

    let view_png = tmp.path().join("view.png");
    run_cli(Cli {
        session: off_dir.clone(),
        command: Command::View {
            mode: "auto".to_string(),
            grid: true,
            max_dim: Some(200),
            rev: Some(1),
            layer: None,
            compare: None,
            grayscale: false,
            diff: false,
            sheet: None,
            output: view_png.clone(),
        },
    })
    .await
    .unwrap();
    assert!(view_png.exists());

    let cmp_png = tmp.path().join("view-compare.png");
    let cmp_out = run_cli(Cli {
        session: off_dir.clone(),
        command: Command::View {
            mode: "full".to_string(),
            grid: true,
            max_dim: Some(200),
            rev: Some(1),
            layer: None,
            compare: Some(off_png.clone()),
            grayscale: true,
            diff: true,
            sheet: None,
            output: cmp_png.clone(),
        },
    })
    .await
    .unwrap();
    assert!(cmp_png.exists());
    assert!(cmp_out.contains("luma_mae="));

    let sheet_png = tmp.path().join("view-sheet.png");
    let sheet_out = run_cli(Cli {
        session: off_dir.clone(),
        command: Command::View {
            mode: "full".to_string(),
            grid: true,
            max_dim: Some(160),
            rev: Some(1),
            layer: None,
            compare: None,
            grayscale: false,
            diff: false,
            sheet: Some("full;center:250,250,500,500;auto;crop:0,0,400,400".to_string()),
            output: sheet_png.clone(),
        },
    })
    .await
    .unwrap();
    assert!(sheet_png.exists());
    assert!(sheet_out.contains("rev=1"));

    let sample_out = run_cli(Cli {
        session: off_dir.clone(),
        command: Command::Sample {
            points: vec!["500,500".to_string()],
        },
    })
    .await
    .unwrap();
    assert!(sample_out.contains('#'));

    run_cli(Cli {
        session: off_dir.clone(),
        command: Command::Export {
            output: off_rm.clone(),
            rev: Some(1),
        },
    })
    .await
    .unwrap();
    assert!(rmscene::parse(&std::fs::read(&off_rm).unwrap()).is_ok());

    run_cli(Cli {
        session: off_dir.clone(),
        command: Command::Undo { count: 1 },
    })
    .await
    .unwrap();
    run_cli(Cli {
        session: off_dir.clone(),
        command: Command::Redo { count: 1 },
    })
    .await
    .unwrap();
    let status_txt = run_cli(Cli {
        session: off_dir.clone(),
        command: Command::Status { exact: false },
    })
    .await
    .unwrap();
    assert!(status_txt.contains("rev: 1"));
    assert!(status_txt.contains(" bytes"));

    let exact_txt = run_cli(Cli {
        session: off_dir,
        command: Command::Status { exact: true },
    })
    .await
    .unwrap();
    assert!(exact_txt.contains("exact="));
}

#[test]
fn iteration3_union_subdivision_variable_stamps_flat_grain_and_cutouts() {
    let space = GridSpace::new(CanvasProfile::PaperPro, Orientation::Landscape);

    // 1. Compound silhouette union merges overlapping blobs + stamps + subtractive cavity with crisp outer + hole outlines and zero internal seam strokes
    let merged = compile_dsl(
        "stamp def lobe\n\
         blob -20,0 0,-25 22,0 0,20\n\
         end\n\
         union #f7f4eb #dce5ee w=8 angle=15 outline=#15202e ow=3.2 res=1.5\n\
           blob 200,200 280,170 360,210 340,290 240,300 180,260\n\
           poly 300,200 420,190 430,280 310,290\n\
           oval 440,240 48,40 rot=10\n\
           rect 450,215 510,265\n\
           stamp lobe 260,180 scale=1.2 rot=-15 warp=1.5 seed=7\n\
           stamp along lobe:2 220,280 360,295 490,270 count=4 sp_jitter=0.4 normal_jitter=5 rot_jitter=12 scale_jitter=0.2 seed=9\n\
           sub oval 320,245 24,20 rot=0\n\
           sub rect 230,235 250,255\n\
           sub poly 390,230 415,230 405,255\n\
           sub blob 460,230 475,225 480,245 465,250\n\
           sub stamp lobe 290,240 scale=0.4 seed=3\n\
         end\n\
         union #f7f4eb w=8 res=2.0\n\
           oval 650,240 40,30\n\
         end\n\
         union fill=off outline=#15202e ow=2.5 res=2.0\n\
           rect 740,200 820,270\n\
         end\n",
        space,
        &BrushState::default(),
        30,
    )
    .unwrap();
    let outline_strokes: Vec<_> = merged
        .strokes
        .iter()
        .filter(|s| s.stroke.line.tool.0 == rmscene::PenTool::CALLIGRAPHY.0)
        .collect();
    // Outer silhouette + interior cavities + outline-only rect
    assert!(
        outline_strokes.len() >= 3,
        "expected outer + cavity + outline-only contours, got {}",
        outline_strokes.len()
    );
    assert!(merged.strokes.len() > outline_strokes.len() + 10);

    // Determinism check: identical union DSL produces identical stroke & point counts across runs
    let merged_repeat = compile_dsl(
        "stamp def lobe\n\
         blob -20,0 0,-25 22,0 0,20\n\
         end\n\
         union #f7f4eb #dce5ee w=8 angle=15 outline=#15202e ow=3.2 res=1.5\n\
           blob 200,200 280,170 360,210 340,290 240,300 180,260\n\
           poly 300,200 420,190 430,280 310,290\n\
           oval 440,240 48,40 rot=10\n\
           rect 450,215 510,265\n\
           stamp lobe 260,180 scale=1.2 rot=-15 warp=1.5 seed=7\n\
           stamp along lobe:2 220,280 360,295 490,270 count=4 sp_jitter=0.4 normal_jitter=5 rot_jitter=12 scale_jitter=0.2 seed=9\n\
           sub oval 320,245 24,20 rot=0\n\
           sub rect 230,235 250,255\n\
           sub poly 390,230 415,230 405,255\n\
           sub blob 460,230 475,225 480,245 465,250\n\
           sub stamp lobe 290,240 scale=0.4 seed=3\n\
         end\n\
         union #f7f4eb w=8 res=2.0\n\
           oval 650,240 40,30\n\
         end\n\
         union fill=off outline=#15202e ow=2.5 res=2.0\n\
           rect 740,200 820,270\n\
         end\n",
        space,
        &BrushState::default(),
        30,
    )
    .unwrap();
    assert_eq!(merged.strokes.len(), merged_repeat.strokes.len());
    let pts_a: usize = merged
        .strokes
        .iter()
        .map(|s| s.stroke.line.points.len())
        .sum();
    let pts_b: usize = merged_repeat
        .strokes
        .iter()
        .map(|s| s.stroke.line.points.len())
        .sum();
    assert_eq!(pts_a, pts_b);

    // 2. Local chord-error subdivision handles tight curling splines without a coarse ceiling
    let tight = compile_dsl(
        "use calligraphy #142d4c w=4 tol=0\n\
         striate #142d4c #5d90b8 count=2 err=0.06 \
           60,600 180,320 340,140 500,190 470,290 360,240 410,160 540,250 | \
           140,640 260,390 400,220 530,260 490,340 390,290 440,220 580,300\n",
        space,
        &BrushState::default(),
        31,
    )
    .unwrap();
    assert!(tight.strokes[0].stroke.line.points.len() > 80);

    // 3. Variable-density `stamp along` perturbs placement, normal offset, rotation & scale deterministically
    let regular = compile_dsl(
        "stamp def dotter\n\
         l #15202e w=3 -8,0 8,0\n\
         end\n\
         stamp along dotter count=6 scale=1.0 align=tangent seed=42 100,300 500,300\n",
        space,
        &BrushState::default(),
        32,
    )
    .unwrap();
    let organic = compile_dsl(
        "stamp def dotter\n\
         l #15202e w=3 -8,0 8,0\n\
         end\n\
         stamp along dotter count=6 scale=1.0 sp_jitter=0.6 normal_jitter=18 rot_jitter=35 scale_jitter=0.4 align=tangent seed=42 100,300 500,300\n",
        space,
        &BrushState::default(),
        32,
    )
    .unwrap();
    assert_eq!(regular.strokes.len(), 6);
    assert_eq!(organic.strokes.len(), 6);
    let max_dy = organic
        .strokes
        .iter()
        .zip(&regular.strokes)
        .map(|(a, b)| (a.stroke.line.points[0].y - b.stroke.line.points[0].y).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_dy > 4.0,
        "expected normal_jitter displacement, max_dy={max_dy}"
    );

    // 4. Explicit `flat` constant-ink mode eliminates taper & pressure variation
    let flat_batch = compile_dsl(
        "use fineliner #15202e w=5 p=0.9 flat tol=0\n\
         l 100,100 900,100\n\
         use flat=off\n\
         s 100,200 500,220 900,200\n",
        space,
        &BrushState::default(),
        33,
    )
    .unwrap();
    let flat_pts = &flat_batch.strokes[0].stroke.line.points;
    let first_w = flat_pts[0].width;
    let first_p = flat_pts[0].pressure;
    assert!(
        flat_pts
            .iter()
            .all(|pt| pt.width == first_w && pt.pressure == first_p),
        "flat mode must produce strictly uniform width & pressure"
    );

    // 5. Native woodblock `grain` texture (rect + poly, single-color & dual-color)
    let grain_batch = compile_dsl(
        "grain #c4b08e #9c8662 w=3 angle=3 density=0.65 len=30:110 tone=0.4 seed=77 50,40 950,240\n\
         grain poly #b8a382 w=2.5 angle=-6 density=0.5 len=60 tone=0.3 seed=88 100,300 600,280 550,450 120,420\n",
        space,
        &BrushState::default(),
        34,
    )
    .unwrap();
    assert!(grain_batch.strokes.len() > 25);
    assert!(
        grain_batch
            .strokes
            .iter()
            .all(|s| s.stroke.line.tool.0 == rmscene::PenTool::PENCIL_2.0)
    );

    // 6. Curved closed-spline clipping (`clip spline`) & subtractive negative-space cutouts (`clip cut`)
    let cut_batch = compile_dsl(
        "clip spline 100,100 900,100 900,650 100,650 inset=0\n\
         clip cut rect 400,200 600,500\n\
         clip cut oval 260,350 40,40 rot=0\n\
         clip cut spline 700,300 760,300 760,400 700,400\n\
         clip cut poly 800,300 840,300 820,400\n\
         use paintbrush #142d4c w=8\n\
         l 50,350 950,350\n\
         clip cut off\n\
         l 50,350 950,350\n",
        space,
        &BrushState::default(),
        35,
    )
    .unwrap();
    // First line sliced into 5 disjoint pieces around the 4 cutouts; second line (after clip cut off) is 1 continuous piece.
    assert!(
        cut_batch.strokes.len() >= 5,
        "expected sliced stroke segments across cutouts, got {}",
        cut_batch.strokes.len()
    );

    // Error paths for Iteration 3 syntax
    for bad in [
        "use flat=maybe",
        "clip spline 0,0 100,100",
        "clip cut",
        "clip cut triangle 0,0 10,10 20,0",
        "clip cut rect 0,0",
        "clip cut poly 0,0 10,10",
        "clip cut spline 0,0 10,10",
        "clip cut oval 0,0",
        "grain 0,0",
        "grain poly 0,0 10,10",
        "union #fff\nblob 0,0 10,0 5,10",
        "union #fff\nend",
        "union #fff\nsub\nend",
        "union #fff\nblob 0,0 10,0\nend",
        "union #fff\npoly 0,0 10,0\nend",
        "union #fff\nrect 0,0\nend",
        "union #fff\noval 0,0\nend",
        "union #fff\nstamp missing 10,10\nend",
    ] {
        assert!(
            compile_dsl(bad, space, &BrushState::default(), 99).is_err(),
            "expected error for: {bad}"
        );
    }
}

#[test]
fn iteration2_brush_inset_clip_adaptive_guides_stamp_along_coherent_warp_and_profiles() {
    let space = GridSpace::new(CanvasProfile::PaperPro, Orientation::Landscape);

    // 1. Brush-aware clip inset keeps wide stroke centerlines strictly inside boundary by half brush radius
    let inset_batch = compile_dsl(
        "clip 100,100 900,650 inset=auto\n\
         use paintbrush #142d4c w=40 p=1.0\n\
         l 0,300 1000,300\n\
         clip poly 150,150 850,150 850,600 150,600 inset=10\n\
         l 0,300 1000,300\n\
         clip 100,100 900,650 inset=0\n\
         l 0,300 1000,300\n",
        space,
        &BrushState::default(),
        10,
    )
    .unwrap();
    assert_eq!(inset_batch.strokes.len(), 3);
    // Stroke 0 (inset=auto, w=40 -> inset=20 -> min_x=120) starts strictly right of stroke 2 (inset=0 -> min_x=100)
    let x_auto = inset_batch.strokes[0].stroke.line.points[0].x;
    let x_zero = inset_batch.strokes[2].stroke.line.points[0].x;
    assert!(
        x_auto > x_zero + 20.0,
        "expected brush inset: auto={x_auto}, zero={x_zero}"
    );

    // 2. Curvature-adaptive guide sampling (tighter err= yields finer vertex density)
    let coarse = compile_dsl(
        "use paintbrush w=6 tol=0\n\
         striate #142d4c #5d90b8 count=3 err=2.0 80,620 220,300 420,120 560,220 | 180,660 320,420 480,260 600,340\n",
        space,
        &BrushState::default(),
        11,
    )
    .unwrap();
    let fine = compile_dsl(
        "use paintbrush w=6 tol=0\n\
         striate #142d4c #5d90b8 count=3 err=0.15 80,620 220,300 420,120 560,220 | 180,660 320,420 480,260 600,340\n",
        space,
        &BrushState::default(),
        11,
    )
    .unwrap();
    let pts_coarse: usize = coarse
        .strokes
        .iter()
        .map(|s| s.stroke.line.points.len())
        .sum();
    let pts_fine: usize = fine
        .strokes
        .iter()
        .map(|s| s.stroke.line.points.len())
        .sum();
    assert!(pts_fine >= pts_coarse);

    // 3. Longitudinal width & pressure profiles (`wp=` and `pp=`) vary width from narrow start -> wide mid -> sharp tip
    let profiled = compile_dsl(
        "use calligraphy #15202e w=10 p=0.9 tol=0 wp=0.25:1.4:0.15 pp=0.4:1.0:0.25\n\
         s 100,400 300,300 500,340 700,260\n",
        space,
        &BrushState::default(),
        12,
    )
    .unwrap();
    let pts = &profiled.strokes[0].stroke.line.points;
    let mid_w = pts[pts.len() / 2].width;
    let tip_w = pts.last().unwrap().width;
    assert!(
        mid_w > tip_w * 2,
        "expected wide belly & pointed tip: mid={mid_w}, tip={tip_w}"
    );

    // 4. Coherent stamp warp keeps identical local vertices locked in registration across fill & outline
    let warped = compile_dsl(
        "stamp def locked\n\
         l #f7f4eb w=6 0,0 20,-10 35,5\n\
         l #15202e w=2 0,0 20,-10 35,5\n\
         end\n\
         stamp locked 400,300 warp=5.0 seed=42\n",
        space,
        &BrushState::default(),
        13,
    )
    .unwrap();
    assert_eq!(warped.strokes.len(), 2);
    let p_fill = warped.strokes[0].stroke.line.points[0];
    let p_ink = warped.strokes[1].stroke.line.points[0];
    assert!((p_fill.x - p_ink.x).abs() < 0.05 && (p_fill.y - p_ink.y).abs() < 0.05);

    // 5. `stamp along` distributes weighted variants with tangent alignment, scale interpolation & flip_alt
    let along = compile_dsl(
        "stamp def claw_a\n\
         blob #f7f4eb outline=#15202e ow=2 -10,4 0,-12 10,4\n\
         end\n\
         stamp def claw_b\n\
         dot #f7f4eb 0,0 r=3\n\
         end\n\
         stamp along claw_a:3,claw_b:1 count=7 scale=1.2 scale_end=0.6 align=tangent warp=2.0 flip_alt seed=99 120,400 260,220 440,180 560,260\n",
        space,
        &BrushState::default(),
        14,
    )
    .unwrap();
    assert!(along.strokes.len() >= 7);

    // Error paths for new syntax
    for bad in [
        "clip 0,0 100,100 inset=-5",
        "use wp=0.5",
        "stamp along",
        "stamp along missing 0,0 100,100",
        "stamp along claw_a align=diagonal 0,0 100,100",
    ] {
        assert!(
            compile_dsl(bad, space, &BrushState::default(), 99).is_err(),
            "expected error for: {bad}"
        );
    }
}

#[test]
fn iteration1_adaptive_sampling_clipping_ribbons_striations_stamps_and_miniatures() {
    let space = GridSpace::new(CanvasProfile::PaperPro, Orientation::Landscape);

    // 1. Adaptive point sampling & simplification slashes straight gradient points vs tol=0
    let unsimplified = compile_dsl(
        "use paintbrush w=24 tol=0\ngrad 0,0 1000,200 #1a3050 #e8d5b0 rows=12\n",
        space,
        &BrushState::default(),
        1,
    )
    .unwrap();
    let simplified = compile_dsl(
        "use paintbrush w=24 tol=0.5\ngrad 0,0 1000,200 #1a3050 #e8d5b0 rows=12\n",
        space,
        &BrushState::default(),
        1,
    )
    .unwrap();
    let pts_raw: usize = unsimplified
        .strokes
        .iter()
        .map(|s| s.stroke.line.points.len())
        .sum();
    let pts_simp: usize = simplified
        .strokes
        .iter()
        .map(|s| s.stroke.line.points.len())
        .sum();
    assert!(
        pts_simp * 2 < pts_raw,
        "expected >50% point reduction on straight grad: raw={pts_raw}, simp={pts_simp}"
    );

    // Explicit max_pts cap enforces per-stroke ceiling
    let capped = compile_dsl(
        "use paintbrush w=10 tol=0 max_pts=6\ns 0,100 300,200 600,100 950,250\n",
        space,
        &BrushState::default(),
        2,
    )
    .unwrap();
    assert!(capped.strokes[0].stroke.line.points.len() <= 6);

    // 2. Reliable miniature 2-point calligraphy marks always emit valid non-empty geometry
    let mini = compile_dsl(
        "use calligraphy #111111 w=2.2 p=0.95 t=0.2\nl 400,300 400.6,300.4\nl 410,300 410,300\n",
        space,
        &BrushState::default(),
        3,
    )
    .unwrap();
    assert_eq!(mini.strokes.len(), 2);
    for s in &mini.strokes {
        assert!(s.stroke.line.points.len() >= 3);
        assert!(s.stroke.line.points.iter().all(|p| p.width > 0));
    }

    // 3. Rectangular & polygonal native clipping prevents bleed outside margins
    let clipped_rect = compile_dsl(
        "clip 100,100 900,650\n\
         use paintbrush #1b3a63 w=12\n\
         l 0,300 1000,300\n\
         l 0,20 1000,20\n\
         clip poly 200,100 800,100 800,600 200,600\n\
         s 50,350 500,250 950,350\n\
         unclip\n\
         l 10,10 990,10\n",
        space,
        &BrushState::default(),
        4,
    )
    .unwrap();
    // Line at y=20 was completely outside clip rect -> dropped, leaving 3 emitted strokes
    assert_eq!(clipped_rect.strokes.len(), 3);
    let min_x_native = space.to_native(99.0, 300.0).x;
    let max_x_native = space.to_native(901.0, 300.0).x;
    for pt in &clipped_rect.strokes[0].stroke.line.points {
        assert!(pt.x >= min_x_native - 2.0 && pt.x <= max_x_native + 2.0);
    }

    // 4. Tapered ribbon & parallel striation primitives between two splines
    let wave = compile_dsl(
        "use paintbrush w=8 layer=wave\n\
         ribbon #142d4c #5d90b8 rows=8 outline=#111824 ow=3.5 100,500 260,260 520,180 | 160,640 360,420 560,320\n\
         striate #e8f1f5 #366996 count=6 w0=2.0 w1=5.0 100,500 260,260 520,180 | 160,640 360,420 560,320\n",
        space,
        &BrushState::default(),
        5,
    )
    .unwrap();
    // 8 ribbon fill rows + 2 outlines + 6 striations = 16 strokes
    assert_eq!(wave.strokes.len(), 16);

    // 5. Reusable named compound stamps with scale, rotation, flip, jitter, and persistence across batches
    let def_batch = compile_dsl(
        "stamp def foam_claw\n\
         blob #f7f4eb #b2c8d8 outline=#15202e ow=2.2 -18,6 -8,-14 14,-10 18,8 0,12\n\
         dot #f7f4eb 12,-18 r=2.5\n\
         end\n\
         stamp foam_claw 300,200 scale=1.2 rot=25 jitter=1.5 seed=7\n",
        space,
        &BrushState::default(),
        6,
    )
    .unwrap();
    assert!(def_batch.final_state.stamps.contains_key("foam_claw"));
    assert!(!def_batch.strokes.is_empty());

    // Reuse persisted stamp in a subsequent batch with flipx/flipy + sx/sy
    let reuse_batch = compile_dsl(
        "stamp foam_claw 450,240 sx=0.8 sy=1.1 flipx flipy rot=-15\n",
        space,
        &def_batch.final_state,
        7,
    )
    .unwrap();
    assert!(!reuse_batch.strokes.is_empty());

    // Error paths for new commands
    for bad in [
        "clip",
        "clip 10,10",
        "clip poly 10,10 20,20",
        "ribbon 10,10 20,20",
        "striate 10,10 | 20,20",
        "stamp",
        "stamp def",
        "stamp def empty_one\nend",
        "stamp def unclosed\nl 0,0 10,10",
        "stamp missing 100,100",
        "end",
    ] {
        assert!(
            compile_dsl(bad, space, &BrushState::default(), 99).is_err(),
            "expected error for: {bad}"
        );
    }

    // SheetTile error paths
    assert!(remarkable_studio::SheetTile::parse_spec("").is_err());
    assert!(remarkable_studio::SheetTile::parse_spec("badtile").is_err());
}

#[test]
fn subprocess_binary_executes_paint_view_export_mcp_and_error_paths() {
    use std::io::Write;
    use std::process::{Command as ProcCommand, Stdio};

    let bin = env!("CARGO_BIN_EXE_remarkable-studio");
    let tmp = TempDir::new().unwrap();
    let session = tmp.path().join("sub");
    let out_png = tmp.path().join("sub.png");
    let out_rm = tmp.path().join("sub.rm");

    // Paint via stdin
    let mut child = ProcCommand::new(bin)
        .args([
            "--session",
            session.to_str().unwrap(),
            "paint",
            "--view",
            "full",
            "--grid",
            "--max-dim",
            "180",
            "--out",
            out_png.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"use paintbrush #2b5a88 w=22\ngrad 0,0 1000,600 #2b5a88 #d8b46c\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("rev=1"));
    assert!(out_png.exists());

    // Export and status via subprocess
    let exp = ProcCommand::new(bin)
        .args([
            "--session",
            session.to_str().unwrap(),
            "export",
            "-o",
            out_rm.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(exp.status.success());
    assert!(rmscene::parse(&std::fs::read(&out_rm).unwrap()).is_ok());

    // MCP mode over real stdio pipes (initializes live viewer on ephemeral port 0, answers JSON-RPC, exits on EOF)
    let mut mcp = ProcCommand::new(bin)
        .args(["--session", session.to_str().unwrap(), "mcp", "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = mcp.stdin.take().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "studio_status", "arguments": {}}})
        )
        .unwrap();
    }
    let mcp_out = mcp.wait_with_output().unwrap();
    assert!(
        mcp_out.status.success(),
        "mcp stderr: {}",
        String::from_utf8_lossy(&mcp_out.stderr)
    );
    let stdout_str = String::from_utf8_lossy(&mcp_out.stdout);
    assert!(stdout_str.contains("remarkable-studio"));
    assert!(stdout_str.contains("viewer_url"));

    // Invalid DSL exits non-zero with a clean stderr diagnostic
    let bad = ProcCommand::new(bin)
        .args([
            "--session",
            session.to_str().unwrap(),
            "paint",
            "--dsl",
            "notacommand 10,10",
        ])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("error:"));

    // Corrupt journal returns typed error on open
    let corrupt_dir = tmp.path().join("corrupt");
    std::fs::create_dir_all(&corrupt_dir).unwrap();
    std::fs::write(corrupt_dir.join("journal.jsonl"), "{not-json\n").unwrap();
    assert!(StudioSession::open(&corrupt_dir).is_err());

    let empty_dir = tmp.path().join("empty");
    std::fs::create_dir_all(&empty_dir).unwrap();
    std::fs::write(empty_dir.join("journal.jsonl"), "\n").unwrap();
    assert!(StudioSession::open(&empty_dir).is_err());
}
