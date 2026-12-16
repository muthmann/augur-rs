use super::{renderer::WgpuInvestigation3dRenderer, *};
use egui_wgpu::wgpu;

fn fixture(count: usize) -> Investigation3dScene {
    Investigation3dScene::new(
        vec![Investigation3dLayer {
            id: "test.points".to_owned(),
            title: "Points".to_owned(),
            visible: true,
            points: (0..count)
                .map(|index| Investigation3dPoint {
                    position: [
                        (index % 100) as f32 / 100.0,
                        ((index / 100) % 100) as f32 / 100.0,
                        (index / 10_000) as f32 / 10.0,
                    ],
                    color: [100, 180, 220, 200],
                    size: 1.0,
                    item_key: Some(StableRowKey::new("points", index.to_string())),
                    label: "point".into(),
                })
                .collect(),
        }],
        None,
    )
}

#[test]
fn gpu_instances_survive_idle_orbit_resize_and_popup_but_change_for_data_and_selection() {
    let Some(render_state) = crate::preview_renderer::test_render_state() else {
        eprintln!("no GPU adapter; skipped");
        return;
    };
    let mut popup = WgpuInvestigation3dRenderer::new(render_state.clone()).unwrap();
    let mut renderer = WgpuInvestigation3dRenderer::new(render_state).unwrap();
    for count in [12_000, 100_000] {
        let mut scene = fixture(count);
        let mut camera = Investigation3dState::default();
        camera.fit_to_scene(&scene);
        let initial_uploads = renderer.instance_uploads;
        renderer.render(&scene, &camera, [128, 128], None).unwrap();
        assert_eq!(renderer.instance_uploads, initial_uploads + 1);
        let render_key = renderer.rendered_key.clone();
        renderer.render(&scene, &camera, [128, 128], None).unwrap();
        assert_eq!(renderer.rendered_key, render_key);
        assert_eq!(renderer.instance_uploads, initial_uploads + 1);
        camera.yaw += 0.1;
        renderer.render(&scene, &camera, [128, 128], None).unwrap();
        assert_ne!(renderer.rendered_key, render_key);
        renderer.render(&scene, &camera, [160, 128], None).unwrap();
        assert_eq!(renderer.instance_uploads, initial_uploads + 1);
        let selected = StableRowKey::new("points", "0");
        renderer
            .render(&scene, &camera, [160, 128], Some(&selected))
            .unwrap();
        assert_eq!(renderer.instance_uploads, initial_uploads + 2);
        assert_eq!(renderer.instance_scratch[0].selected, 1.0);
        scene.layers[0].points[0].color = [255, 0, 0, 255];
        scene = Investigation3dScene::new(scene.layers, scene.focus_volume);
        renderer
            .render(&scene, &camera, [160, 128], Some(&selected))
            .unwrap();
        assert_eq!(renderer.instance_uploads, initial_uploads + 3);
        assert_eq!(renderer.instance_scratch[0].color, [255, 0, 0, 255]);
        popup.render(&scene, &camera, [128, 128], None).unwrap();
        let popup_uploads = popup.instance_uploads;
        popup.render(&scene, &camera, [128, 128], None).unwrap();
        assert_eq!(popup.instance_uploads, popup_uploads);
        renderer
            .device()
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .unwrap();
    }
}

#[test]
#[ignore = "release CPU+GPU comparison; run explicitly with --release --ignored --nocapture"]
fn retained_3d_performance_comparison() {
    let Some(render_state) = crate::preview_renderer::test_render_state() else {
        eprintln!("no GPU adapter; skipped");
        return;
    };
    let mut renderer = WgpuInvestigation3dRenderer::new(render_state).unwrap();
    for count in [12_000, 100_000] {
        let scene = fixture(count);
        let mut camera = Investigation3dState::default();
        camera.fit_to_scene(&scene);
        for force_upload in [true, false] {
            let initial_bytes = renderer.instance_upload_bytes;
            let mut elapsed = Vec::new();
            for iteration in 0..18 {
                camera.yaw += 0.01;
                if force_upload {
                    renderer.instances_key = None;
                    renderer.rendered_key = None;
                }
                let started = std::time::Instant::now();
                renderer.render(&scene, &camera, [640, 480], None).unwrap();
                renderer
                    .device()
                    .poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: None,
                    })
                    .unwrap();
                if iteration >= 3 {
                    elapsed.push(started.elapsed().as_secs_f64() * 1000.0);
                }
            }
            elapsed.sort_by(f64::total_cmp);
            eprintln!("3D points={count} force_upload={force_upload} median_ms={:.6} p95_ms={:.6} uploaded_bytes={}",elapsed[elapsed.len()/2],elapsed[elapsed.len()-1],renderer.instance_upload_bytes-initial_bytes);
        }
        let started = std::time::Instant::now();
        let initial_bytes = renderer.instance_upload_bytes;
        for _ in 0..100 {
            renderer.render(&scene, &camera, [640, 480], None).unwrap();
        }
        eprintln!(
            "3D idle points={count} mean_us={:.6} uploaded_bytes={}",
            started.elapsed().as_secs_f64() * 10000.0,
            renderer.instance_upload_bytes - initial_bytes
        );
    }
}
