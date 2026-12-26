use crate::ai::hardware::{detect_hardware, HardwareInfo, PerfProfile};
use crate::ai::visual_embed::compute_visual_embedding;
use crate::backup::is_target_due;
use crate::media::video::parse_iso6709_gps;
use crate::search::fulltext::{FullTextDocument, FullTextIndex};
use crate::search::geo::OfflineGeocoder;
use crate::search::query_parser::parse_query;
use crate::search::vector::VectorIndex;
use crate::state::{is_loopback_host, is_usable_lan_v4};
use std::net::Ipv4Addr;
use crate::storage::db::{BackupTargetInput, Database, NewPhotoInput};
use crate::storage::files::{hash_file_quick_sha256, Sha256};
use crate::storage::pack::PackStore;
use image::{DynamicImage, Rgb, RgbImage};
use roaring::RoaringBitmap;
use std::path::PathBuf;
use uuid::Uuid;

fn temp_test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lumina_test_{tag}_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn test_pack_store_append_read_and_reopen() {
    let dir = temp_test_dir("pack");
    let loc1;
    let loc2;
    {
        let pack = PackStore::open(&dir, "thumbs").unwrap();
        loc1 = pack.append(b"hello webp thumbnail 1").unwrap();
        loc2 = pack.append(b"second webp blob with more bytes 1234567890").unwrap();
        pack.flush().unwrap();
        assert_eq!(pack.read(loc1).unwrap(), b"hello webp thumbnail 1");
        assert_eq!(pack.read(loc2).unwrap(), b"second webp blob with more bytes 1234567890");
    }
    // Reopen and verify persistence
    let pack2 = PackStore::open(&dir, "thumbs").unwrap();
    assert_eq!(pack2.read(loc1).unwrap(), b"hello webp thumbnail 1");
    assert_eq!(pack2.read(loc2).unwrap(), b"second webp blob with more bytes 1234567890");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_vector_index_quantized_search_filter_and_reopen() {
    let dir = temp_test_dir("vec");
    let vpath = dir.join("test.lvec");

    let make_vec = |seed: usize, dim: usize| -> Vec<f32> {
        let mut v = vec![0.0f32; dim];
        for i in 0..dim {
            v[i] = (((i * 31 + seed * 97) % 200) as f32 - 100.0) / 100.0;
        }
        v
    };

    let target = make_vec(7, 256);
    {
        let idx = VectorIndex::open(&vpath).unwrap();
        for id in 1u64..=50 {
            idx.upsert(id, &make_vec(id as usize, 256)).unwrap();
        }
        assert_eq!(idx.len(), 50);

        let hits = idx.search(&target, 5, None, 0.5);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].id, 7);
        assert!(hits[0].score > 0.98);

        // Filtered search excluding id=7
        let mut mask = RoaringBitmap::new();
        for id in 1u32..=50 {
            if id != 7 {
                mask.insert(id);
            }
        }
        let filtered = idx.search(&target, 5, Some(&mask), -1.0);
        assert!(filtered.iter().all(|m| m.id != 7));

        // Remove id=7
        idx.remove(7).unwrap();
        assert_eq!(idx.len(), 49);
    }

    // Reopen and verify removal persisted
    let idx2 = VectorIndex::open(&vpath).unwrap();
    assert_eq!(idx2.len(), 49);
    assert!(idx2.get_vector_f32(7).is_none());
    assert!(idx2.get_vector_f32(8).is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_chinese_fulltext_tantivy_jieba() {
    let dir = temp_test_dir("ft");
    let ft = FullTextIndex::open(&dir).unwrap();
    ft.upsert(
        &FullTextDocument {
            photo_id: 101,
            ocr_text: "增值税电子普通发票 咖啡厅消费合计 88.00元".into(),
            location: "中国 北京".into(),
            tags: "美食 下午茶".into(),
            people: "张三".into(),
            albums: "2025北京行".into(),
            filename: "IMG_20250101.jpg".into(),
            camera: "Sony ILCE-7M4".into(),
        },
        true,
    )
    .unwrap();

    let hits_ocr = ft.search("发票", true, 10).unwrap();
    assert_eq!(hits_ocr.len(), 1);
    assert_eq!(hits_ocr[0].0, 101);

    let hits_loc = ft.search("北京 咖啡", false, 10).unwrap();
    assert_eq!(hits_loc.len(), 1);
    assert_eq!(hits_loc[0].0, 101);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_offline_geocoder_and_query_parser() {
    let dir = temp_test_dir("geo");
    let geo = OfflineGeocoder::load(&dir);

    let bj = geo.reverse(39.91, 116.40).expect("Beijing should match");
    assert_eq!(bj.city, "北京");
    let tk = geo.reverse(35.68, 139.65).expect("Tokyo should match");
    assert_eq!(tk.city, "东京");

    // Verify ISO 6709 MP4/MOV mobile video GPS parser
    let (vlat, vlon) = parse_iso6709_gps("+35.6762+139.6503+040.000/").expect("ISO6709 Tokyo");
    assert!((vlat - 35.6762).abs() < 1e-4 && (vlon - 139.6503).abs() < 1e-4);
    let (slat, slon) = parse_iso6709_gps("-33.8688+151.2093/").expect("ISO6709 Sydney");
    assert!((slat + 33.8688).abs() < 1e-4 && (slon - 151.2093).abs() < 1e-4);

    let people = vec![(1, "小明".to_string()), (2, "小红".to_string())];
    let parsed = parse_query(
        "去年夏天在东京拍的拉面 小明 -截图 camera:sony",
        &people,
        geo.known_place_names(),
    );
    assert!(parsed.filter.date_from_ms.is_some());
    assert!(parsed.filter.date_to_ms.is_some());
    assert_eq!(parsed.filter.location_like.as_deref(), Some("东京"));
    assert_eq!(parsed.filter.camera_like.as_deref(), Some("sony"));
    assert_eq!(parsed.filter.person_ids, vec![1]);
    assert_eq!(parsed.exclude_terms, vec!["截图".to_string()]);
    assert_eq!(parsed.semantic_text, "拉面");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_visual_embedding_similarity_and_sqlite_buckets() {
    // Same-color gradient images should be very similar; inverted image should be dissimilar
    let mut img_a = RgbImage::new(64, 64);
    let mut img_b = RgbImage::new(64, 64);
    let mut img_c = RgbImage::new(64, 64);
    for y in 0..64 {
        for x in 0..64 {
            img_a.put_pixel(x, y, Rgb([(x * 4) as u8, (y * 4) as u8, 40]));
            img_b.put_pixel(x, y, Rgb([((x * 4).saturating_add(4)) as u8, (y * 4) as u8, 44]));
            img_c.put_pixel(x, y, Rgb([250 - (x * 3) as u8, 30, 220 - (y * 3) as u8]));
        }
    }
    let ea = compute_visual_embedding(&DynamicImage::ImageRgb8(img_a));
    let eb = compute_visual_embedding(&DynamicImage::ImageRgb8(img_b));
    let ec = compute_visual_embedding(&DynamicImage::ImageRgb8(img_c));
    let sim_ab: f32 = ea.iter().zip(&eb).map(|(x, y)| x * y).sum();
    let sim_ac: f32 = ea.iter().zip(&ec).map(|(x, y)| x * y).sum();
    assert!(sim_ab > 0.95, "Expected similar images score > 0.95, got {sim_ab}");
    assert!(sim_ab > sim_ac + 0.3, "Expected sim_ab ({sim_ab}) >> sim_ac ({sim_ac})");

    // SQLite DB bucket & dedup test
    let dir = temp_test_dir("db");
    let db = Database::open(&dir.join("library.db")).unwrap();
    let id = db
        .insert_photo(&NewPhotoInput {
            blake3: "abc123".into(),
            filename: "test.jpg".into(),
            orig_path: "2025/08/abc123_test.jpg".into(),
            file_size: 12345,
            mime_type: "image/jpeg".into(),
            media_type: "photo".into(),
            width: 1920,
            height: 1080,
            thumbhash: None,
            thumb_pack_id: None,
            thumb_offset: None,
            thumb_len: None,
            preview_pack_id: None,
            preview_offset: None,
            preview_len: None,
            taken_at: 1755000000000,
            camera_make: Some("Sony".into()),
            camera_model: Some("A7M4".into()),
            lens_model: None,
            focal_length: Some(35.0),
            aperture: Some(1.4),
            shutter_speed: Some("1/500s".into()),
            iso: Some(100),
            gps_lat: Some(39.9042),
            gps_lon: Some(116.4074),
            country: Some("中国".into()),
            admin1: Some("北京".into()),
            city: Some("北京".into()),
            location_name: Some("中国 北京".into()),
            dominant_color: Some("#334455".into()),
            duration_ms: None,
            index_flags: 1,
            quick_hash: None,
            cloud_asset_id: None,
        })
        .unwrap();
    assert_eq!(db.find_photo_id_by_blake3("abc123").unwrap(), Some(id));
    let buckets = db.get_time_buckets(false, None, false, None, None).unwrap();
    assert_eq!(buckets.len(), 1);
    assert_eq!(buckets[0].count, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_hardware_detection_and_perf_profile_bounds() {
    let dir = temp_test_dir("hw");
    let hw = detect_hardware(&dir);
    assert_eq!(hw.machine_id.len(), 16);
    assert!(hw.logical_cores >= 1);
    assert!(hw.total_ram_mb >= 1024);

    // Low-spec NAS simulation (4 cores, 4GB RAM, no DirectML)
    let nas_hw = HardwareInfo {
        machine_id: "nas0000000000001".into(),
        os: "linux".into(),
        cpu_name: "Intel N100".into(),
        logical_cores: 4,
        total_ram_mb: 4096,
        gpus: vec![],
        directml_dll_present: false,
    };
    let nas_prof = PerfProfile::heuristic(&nas_hw);
    assert_eq!(nas_prof.clip_backend, "cpu");
    assert_eq!(nas_prof.intra_threads, 1);
    assert!(nas_prof.clip_workers <= 3);
    assert!(nas_prof.turbo_workers() <= 4);

    // Over-provisioned manual input gets safely clamped & DirectML rejected when DLL absent
    let bad = PerfProfile {
        source: "manual".into(),
        clip_backend: "directml".into(),
        clip_batch_size: 99,
        clip_workers: 64,
        cpu_workers: 64,
        intra_threads: 32,
        vector_threads: 128,
        measured_tps: None,
        notes: None,
    }
    .sanitized(&nas_hw);
    assert_eq!(bad.clip_backend, "cpu");
    assert_eq!(bad.clip_batch_size, 8);
    assert!(bad.clip_workers <= 4);
    assert!(bad.cpu_workers <= 4);
    assert!(bad.intra_threads <= 4);
    assert!(bad.vector_threads <= 4);

    // High-spec workstation with DirectML (16 cores, 32GB RAM)
    let ws_hw = HardwareInfo {
        machine_id: "ws00000000000002".into(),
        os: "windows".into(),
        cpu_name: "Core i7".into(),
        logical_cores: 16,
        total_ram_mb: 32768,
        gpus: vec!["Intel Iris Xe".into()],
        directml_dll_present: true,
    };
    let ws_prof = PerfProfile::heuristic(&ws_hw);
    assert_eq!(ws_prof.intra_threads, 2);
    assert_eq!(ws_prof.clip_batch_size, 4);
    assert!(ws_prof.clip_workers >= 4 && ws_prof.clip_workers <= 6);

    assert!(is_loopback_host("127.0.0.1"));
    assert!(is_loopback_host("localhost"));
    assert!(is_loopback_host("::1"));
    assert!(!is_loopback_host("0.0.0.0"));
    assert!(!is_loopback_host("192.168.1.10"));
    assert!(is_usable_lan_v4(Ipv4Addr::new(192, 168, 1, 13)));
    assert!(!is_usable_lan_v4(Ipv4Addr::new(198, 18, 0, 1)));
    assert!(!is_usable_lan_v4(Ipv4Addr::new(198, 18, 0, 0)));
    assert!(!is_usable_lan_v4(Ipv4Addr::new(169, 254, 1, 2)));
    assert!(!is_usable_lan_v4(Ipv4Addr::new(127, 0, 0, 1)));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_backup_vacuum_into_targets_and_scheduler() {
    let dir = temp_test_dir("bk");
    let db = Database::open(&dir.join("library.db")).unwrap();

    let target = db
        .create_backup_target(&BackupTargetInput {
            name: "Local NAS".into(),
            kind: "local".into(),
            remote_path: dir.join("remote").to_string_lossy().to_string(),
            ftp_host: None,
            ftp_port: None,
            ftp_user: None,
            ftp_pass: None,
            include_indexes: true,
            schedule_enabled: true,
            schedule_interval_hours: 24,
            schedule_hour: 3,
            retention_count: 7,
        })
        .unwrap();
    assert_eq!(target.kind, "local");
    assert!(target.include_indexes);
    assert!(target.schedule_enabled);

    // Online WAL-safe VACUUM INTO snapshot
    let snap_db = dir.join("snap.db");
    db.vacuum_into_file(&snap_db).unwrap();
    assert!(snap_db.exists());
    assert!(std::fs::metadata(&snap_db).unwrap().len() > 4096);

    // Scheduler due logic
    let now_ms = 1_766_650_000_000i64;
    assert!(is_target_due(&target, now_ms, 3));
    assert!(!is_target_due(&target, now_ms, 14));
    let mut recent = target.clone();
    recent.last_backup_at = Some(now_ms - 1_000_000);
    assert!(!is_target_due(&recent, now_ms, 3));

    // Verify FIPS 180-4 SHA-256 test vectors + cross-platform 128 KiB `quick_hash`
    let mut h_empty = Sha256::new();
    assert_eq!(
        h_empty.finalize_hex(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let mut h_abc = Sha256::new();
    h_abc.update(b"abc");
    assert_eq!(
        h_abc.finalize_hex(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    // File > 128 KiB: quick_hash reads strictly head 64 KiB + tail 64 KiB + little-endian u64 size
    let big_path = dir.join("sample_200k.bin");
    let mut data = vec![0x11u8; 200_000];
    data[0] = 0xAA;
    data[199_999] = 0xBB;
    std::fs::write(&big_path, &data).unwrap();
    let qh1 = hash_file_quick_sha256(&big_path).unwrap();
    assert_eq!(qh1.len(), 64);
    // Changing tail byte changes quick_hash
    data[199_999] = 0xCC;
    std::fs::write(&big_path, &data).unwrap();
    let qh2 = hash_file_quick_sha256(&big_path).unwrap();
    assert_ne!(qh1, qh2);

    let _ = std::fs::remove_dir_all(&dir);
}
