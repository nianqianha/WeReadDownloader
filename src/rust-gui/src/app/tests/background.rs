use super::*;
use std::sync::mpsc::{channel, Sender};

fn two_books(ctx: &egui::Context) -> (App, Sender<Event>, u64) {
    let mut app = App::demo_app(ctx, Page::Workshop);
    let (tx, rx) = channel();
    app.rx = rx;
    app.queue = DownloadQueue::default();
    for book in &app.results[..2] {
        assert!(app.queue.enqueue(book));
    }
    app.start_queue(ctx);
    let first = job_id(&app, JobAction::Export);
    assert_eq!(app.jobs[&first].book_id, app.results[0].book_id);
    (app, tx, first)
}

// eframe skips ui() while the window is hidden or minimized. Exercise the real
// logic callback so moving this work back into paint() breaks the test.
fn background_frame(app: &mut App, ctx: &egui::Context, minimized: bool) {
    let mut input = egui::RawInput::default();
    let viewport = input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
    viewport.minimized = Some(minimized);
    viewport.occluded = Some(!minimized);
    let mut frame = eframe::Frame::_new_kittest();
    let _ = ctx.run_logic(&input, |ctx| eframe::App::logic(app, ctx, &mut frame));
}

#[test]
fn queue_continues_once_without_rendering_and_keeps_results_on_restore() {
    for minimized in [false, true] {
        for code in [0, 23] {
            let ctx = egui::Context::default();
            let (mut app, tx, first) = two_books(&ctx);
            let first_id = app.results[0].book_id.clone();
            let sample = TestExport::new(&mut app, &first_id);
            if code == 0 {
                tx.send(Event::JobLine {
                    job: first,
                    line: sample.done_line(),
                })
                .unwrap();
            }
            tx.send(Event::JobEnd { job: first, code }).unwrap();
            background_frame(&mut app, &ctx, minimized);
            let second = job_id(&app, JobAction::Export);
            assert_eq!(app.jobs[&second].book_id, app.results[1].book_id);
            assert_eq!(app.queue.failed(), usize::from(code != 0));

            tx.send(Event::JobEnd { job: first, code }).unwrap();
            tx.send(Event::JobLine {
                job: second,
                line: "[2/8] Fetching chapter UID 37".into(),
            })
            .unwrap();
            background_frame(&mut app, &ctx, minimized);
            assert_eq!(app.progress, 0.25);
            render_app_frames(&mut app, &ctx);
            assert_eq!(job_id(&app, JobAction::Export), second);
            assert_eq!(app.queue.failed(), usize::from(code != 0));
            assert_eq!(
                app.run_log
                    .iter()
                    .filter(|s| s.contains("下载完成"))
                    .count(),
                usize::from(code == 0)
            );
        }
    }
}

#[test]
fn pause_in_background_keeps_the_interrupted_book_for_resume() {
    let ctx = egui::Context::default();
    let (mut app, tx, first) = two_books(&ctx);
    app.pause_or_stop(&ctx);
    tx.send(Event::JobEnd {
        job: first,
        code: -1,
    })
    .unwrap();
    background_frame(&mut app, &ctx, false);
    assert!(app.queue.paused() && app.jobs.is_empty());
    assert_eq!(app.queue.pending.len(), 2);
    app.start_queue(&ctx);
    let resumed = job_id(&app, JobAction::Export);
    assert_ne!(resumed, first);
    assert_eq!(app.jobs[&resumed].book_id, app.results[0].book_id);
    assert_eq!(app.queue.failed(), 0);
}

#[cfg(windows)]
#[test]
fn exit_does_not_start_another_book_in_the_last_frame() {
    for explicit_exit in [false, true] {
        let ctx = egui::Context::default();
        let (mut app, tx, first) = two_books(&ctx);
        let mut input = egui::RawInput::default();
        if explicit_exit {
            app.request_exit(&ctx);
        } else {
            // Without a tray the native close event must really exit.
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .events
                .push(egui::ViewportEvent::Close);
        }
        let first_id = app.results[0].book_id.clone();
        let sample = TestExport::new(&mut app, &first_id);
        let code = if explicit_exit { 0 } else { 23 };
        tx.send(Event::JobLine {
            job: first,
            line: sample.done_line(),
        })
        .unwrap();
        tx.send(Event::JobEnd { job: first, code }).unwrap();
        let mut frame = eframe::Frame::_new_kittest();
        let output = ctx.run_logic(&input, |ctx| eframe::App::logic(&mut app, ctx, &mut frame));
        let mut commands = output.viewport_commands.values().flatten();
        if explicit_exit {
            assert!(commands.any(|c| *c == egui::ViewportCommand::Close));
        } else {
            assert!(!commands.any(|c| *c == egui::ViewportCommand::CancelClose));
        }
        assert!(app.current_export_job.is_none());
        assert_eq!(app.queue.pending.len(), 1);
        assert_eq!(
            app.run_log
                .iter()
                .filter(|s| s.contains("下载完成"))
                .count(),
            usize::from(code == 0)
        );
        assert!(!app
            .jobs
            .values()
            .any(|j| j.book_id == app.results[1].book_id));
    }
}

#[cfg(windows)]
#[test]
fn native_close_waits_for_the_terminal_event_then_closes_without_restarting() {
    let ctx = egui::Context::default();
    let (mut app, tx, job) = two_books(&ctx);
    let first_id = app.results[0].book_id.clone();
    let sample = TestExport::new(&mut app, &first_id);
    tx.send(Event::JobLine {
        job,
        line: sample.done_line(),
    })
    .unwrap();
    let mut frame = eframe::Frame::_new_kittest();
    let mut draw = |app: &mut App, input| {
        let mut out = ctx.run_ui(input, |ui| {
            eframe::App::logic(app, ui.ctx(), &mut frame);
            eframe::App::ui(app, ui, &mut frame);
        });
        out.textures_delta.clear();
        out.viewport_output
            .remove(&egui::ViewportId::ROOT)
            .unwrap()
            .commands
    };
    let mut input = egui::RawInput::default();
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);
    let commands = draw(&mut app, input);
    assert!(commands.contains(&egui::ViewportCommand::CancelClose));
    assert!(!commands.contains(&egui::ViewportCommand::Close));
    assert_eq!(app.current_export_job, Some(job));
    tx.send(Event::JobEnd { job, code: 0 }).unwrap();
    let commands = draw(&mut app, egui::RawInput::default());
    assert!(commands.contains(&egui::ViewportCommand::Close));
    assert!(!commands.contains(&egui::ViewportCommand::CancelClose));
    assert!(app.current_export_job.is_none());
    assert_eq!(app.queue.pending.len(), 1);
    assert!(app.run_log.iter().any(|s| s.contains("下载完成")));
}

#[cfg(windows)]
#[test]
fn delayed_shutdown_shows_the_window_once_and_still_waits_for_the_worker() {
    let ctx = egui::Context::default();
    let (mut app, tx, job) = two_books(&ctx);
    app.tray_state.on_close_request(true);
    app.request_exit(&ctx);
    let poll = |app: &mut App, stopped| {
        let out = ctx.run_logic(&egui::RawInput::default(), |ctx| {
            app.finish_on_exit(ctx, stopped)
        });
        out.viewport_commands
            .into_values()
            .flatten()
            .collect::<Vec<_>>()
    };
    assert!(!poll(&mut app, false).contains(&egui::ViewportCommand::Close));
    assert!(matches!(app.exit_wait, ExitWait::Workers(_)));
    app.exit_wait = ExitWait::Workers(Instant::now());
    let commands = poll(&mut app, false);
    assert!(commands.contains(&egui::ViewportCommand::Visible(true)));
    assert!(commands.contains(&egui::ViewportCommand::Minimized(false)));
    assert!(!commands.contains(&egui::ViewportCommand::Close));
    assert!(!app.tray_state.is_hidden());
    assert!(matches!(app.exit_wait, ExitWait::SlowWorkers));
    assert!(!poll(&mut app, false).contains(&egui::ViewportCommand::Visible(true)));
    assert!(!poll(&mut app, true).contains(&egui::ViewportCommand::Close));
    assert!(matches!(app.exit_wait, ExitWait::Events(_)));
    tx.send(Event::JobEnd { job, code: -1 }).unwrap();
    assert!(poll(&mut app, true).contains(&egui::ViewportCommand::Close));
    assert_eq!(app.queue.pending.len(), 1);
}

#[cfg(windows)]
#[test]
fn exit_checks_the_terminal_result_after_a_backlog_without_logging_progress() {
    for late_line in [None, Some("FAILED network"), Some("[UNRESOLVED] 42")] {
        let ctx = egui::Context::default();
        let (mut app, tx, job) = two_books(&ctx);
        let first_id = app.results[0].book_id.clone();
        let sample = TestExport::new(&mut app, &first_id);
        for _ in 0..2048 {
            tx.send(Event::JobLine {
                job,
                line: "[2/8] Fetching chapter UID 37".into(),
            })
            .unwrap();
        }
        tx.send(Event::JobLine {
            job,
            line: sample.done_line(),
        })
        .unwrap();
        if let Some(line) = late_line {
            tx.send(Event::JobLine {
                job,
                line: line.into(),
            })
            .unwrap();
        }
        app.request_exit(&ctx);
        background_frame(&mut app, &ctx, false);
        assert_eq!(app.current_export_job, Some(job));
        assert_eq!(app.progress, 0.0);
        assert!(matches!(app.exit_wait, ExitWait::Events(_)));
        tx.send(Event::JobEnd { job, code: 0 }).unwrap();
        background_frame(&mut app, &ctx, false);
        assert!(app.current_export_job.is_none());
        assert_eq!(app.queue.pending.len(), 1);
        assert_eq!(
            app.run_log.iter().any(|s| s.contains("下载完成")),
            late_line.is_none()
        );
        assert!(app.run_log.iter().all(|s| !s.contains("Fetching chapter")));
        if late_line.is_some() {
            assert_eq!(app.progress, 0.0);
        }
    }
}

#[cfg(windows)]
#[test]
fn exit_never_credits_a_done_marker_without_a_terminal_event() {
    let ctx = egui::Context::default();
    let (mut app, tx, job) = two_books(&ctx);
    let first_id = app.results[0].book_id.clone();
    let sample = TestExport::new(&mut app, &first_id);
    tx.send(Event::JobLine {
        job,
        line: sample.done_line(),
    })
    .unwrap();
    app.request_exit(&ctx);
    background_frame(&mut app, &ctx, false);
    assert_eq!(app.current_export_job, Some(job));
    app.exit_wait = ExitWait::Events(Instant::now());
    background_frame(&mut app, &ctx, false);
    assert!(app.current_export_job.is_none());
    assert!(app.run_log.iter().all(|s| !s.contains("下载完成")));
    assert_eq!(app.queue.pending.len(), 1);
}

#[cfg(windows)]
#[test]
fn exiting_skips_a_successful_probe_and_an_export_waiting_for_a_scan() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    let (tx, rx) = channel();
    app.rx = rx;
    app.start_download_selected(&ctx);
    let job = job_id(&app, JobAction::Probe);
    tx.send(Event::JobLine {
        job,
        line: "PROBE_OK; chapter_uid: 1".into(),
    })
    .unwrap();
    tx.send(Event::JobEnd { job, code: 0 }).unwrap();
    app.request_exit(&ctx);
    background_frame(&mut app, &ctx, false);
    assert!(app.current_export_job.is_none());

    let mut app = App::demo_app(&ctx, Page::Workshop);
    let job = app.alloc_job(JobAction::Export, "12000001", "未启动");
    app.current_export_job = Some(job);
    app.pending_export = Some(vec!["waiting".into()]);
    app.request_exit(&ctx);
    background_frame(&mut app, &ctx, false);
    assert!(app.pending_export.is_some());
    assert_eq!(app.current_export_job, Some(job));
    assert!(matches!(app.exit_wait, ExitWait::Idle));
}
