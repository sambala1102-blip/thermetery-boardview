// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 Thermetery Technology LLC

//! `.fz` parser tests. Only self-generated data: zlib vectors made with
//! Python's zlib, a synthetic parity-valid RC6 key, and tiny hand-written
//! Extracta text. No proprietary boardview files, no real keys.

use bv_core::fz;
use bv_core::{Layer, NO_NET};

// Generated with Python zlib (levels/strategies noted); plaintexts are rebuilt in Rust.
const Z_STORED: &str = "7801011200edff68656c6c6f2073746f72656420626c6f636b425106f1";
const Z_PATTERN_FIXED: &str = "7801737472761c45a368140d1c02006b28e809";
const Z_LCG_DYNAMIC: &str = "78da25d6d9b525210805d07fa3d00c442352c93f86bba9dbbdde5c2570269c679e35e769f38d7b5e5bbbbdb962ddddcf8c1e73cfd8bb8fdcfbc41a73ad9eef9edc9177e7f41173ee97fdceb75acedeeb6b44346ff7bc2f46f4b3df764ac618b3afde4e158ad3cf1d99b7f571aa6cdc88152f56bf7d8f75c283b37e1adac878e9539e97b96eae7def9deb8cb9fbbc6beda9d0bb63f43d478b335bae6606a7cf9ae8e5b8e3a666afeacd831e8a3bc76ef78eb84b2f714eb4758c17435d1d768fbd1e2b73b4db8691d7db67af7b9507ccf3c4cdd86dccb9ee69ab9dd7d5bfe1b9b573acbd8cfc96464f33f9069b82da069af76077aab07aaa8cfd0c3a8dd827cc72cdf55a5baf9f38bb83a99be48c363e00e2b4d31dd6569f4e888548383f688e358d38d32ce9af99a7fa7c3b3b94f4bff7184885d799b7eb6b9ef0ea8ae8773f9d1da0ac5cef248c8c817d1ffd648f0ec31d4e03f5add37ddd0faa664ea02e44bed57b8db7d61c5922d8c67b2bd47256de5bdfc5e879a8465d548de25563fbbeb34773d038e91fcc734e6f1ca49c164937088ff3f4b81ffef17aa149c0744c04e607e0ceb6c98766c8c7f1b9bf514e2bbda08f4c89a2dda7de9ad154d5df7bdad371438657d679630ddd8ed720da139ef9fa25030eb981776727b50f5e18658805da46752da3ed4da1e48bc60e969777d24e99c884d402049cc75a199d46eaef413b25d05d222414fae8f7981137b0643e1498ba159ac9a998f32d70dff31dd08963d04b44bd7dcd328f2ecc0eb1051b623decabc77e9ede7b872655c7d5aebfed62b3d367372bf3a8a12d227eed703331ea68657b98d2ff6cada62ea598ffd1272ef895bf40084fc65189a4887aa391ab98e7498736a74a0396d06344f0d3f9a1c7012843b3111ff4fd81739df4c5c0e7520061a2810c7eb4b3b43196ba2db905997d6581b9eadf6d7f9065521fb4393ff90fd18070cde1b7ed7b7876a6afbb0cc2fa9ba9f4c03632e009a3e1f9c62b1ad8e523a6177851f31d1a1ec371581d7e2e128eb8601cb9e531dabeaba03373c5a5b001a7b3a6b35abe42f4997d0f33443e2aa804e2abcef0c06d44fec5e4ab5f554551d6a36a51169ccc76e8697d11fe0683ca8cdc5c21f4a2744774c7e794ac5500927b32595912d544daaa362bc9e50d28d83e76ea15f5ed8108227cd4bc4a8ad86cd93a6e0fbd14ab645fb137fa25c3c637dd31b762e113a5e76c9817b1a1b5f3964665f4c9924685ca96f5d3081c8f07e2a4970acc4257d351c441161bbc4e98a7be7aef8d5a55837c2be9ad9b267bf63bc390baa07519cd2dd716d0cc944b15b40ef8e4c386f86dbcd42bd8aa05f213730b6cd59c0c10c34429487779f67144a5b69d2288ccd046a57a451f2b243650deaacd516e00702f013c0eb3206b93d66a618eb221a2b8d943a4e5597d11ebacfc38b533b565a545a7052373134028f22538c5a0be2ae03b3e5e691bc7a8681572abac2ee69a90b0f0c49808acb8eb0c459e7403cc493085d8c1d4287080276491443a365cbd7a5a5a7eee080a1b5eb94eef358a6485925f51d3aabd26a1029804ee27a19cfd830e2bef5b4fa3b616e56c9bd2e2c902495b418683672b7aed0ac79b4cda9449d37325454b3e8b7d1f9bda8958d21adc46b4774baf3245589dea1a2c5f408a80cd085338b45acd34d54bf7e55d44fa33dbb17b25d27fd64587754dd0ca2c460924929e1335f78d513b19cab320e6deca5ffd0acd52379aa02be6758701b5c6a9eb0962582b86bcac472edfd70ff7cb61cb4680963d961b92bd7beb2220d202b815549ec46eb77974d818c7d09ab6906a619216fb8821f7b64b3916ab4025271d5adee464b7c1195b9681a060744a96a23a179bd0148bbd5c67bffdff4b5109eefc477b8552c9b0560f61d0ae0c7ae1b0f6ca2f467281118db9be1be1970ea803f150c44842a3ae209fbac5675d2a1718ec34e7c1be7cd69740d48b8eb0cda35598f49dbdffe617bdae8ff7fb3593d5f5f395515d61f777d3399e163d12c0ceb737a234cc7a1a929d29462a596dc2ba7e6d32349631291fd194f64a8a582cd30b6efd1423b57bdcb82cf2a86d51ba0ce7c8c1aa24ecfa16e666a0570118b4a0a349b8b59fac03a514a4ae868cbac2e2c6d5c98cf2ce6da52e32e5aee37740804fdddc08473ccf8a21a1e39e37ab2a5c5a59ea0750fbd2ca";
const Z_LCG_LEVEL1: &str = "78012595c11142410843ef54011d24501121fdd7e0ecd7cbd7711508c95b2cb6810d5c692f7ae2d06c4d2e98c48033599e5976a13b7d5a0fad31342630e714aec3c87c4f9201665ac762eedc70c6ac4276c6be42dc5c95adc8da5796229bc74ee5542f3316ef5325619e617acf6eb947127a0b9350f7e058a7aa1c547011eed0a41578139d4b259b50ec86ea1da2501352519d2bee327a7d62811dcdac8a4bb65da1285a7db3d3d248031eb3644e14d0dae8d84b54887dd3e3eae92a5cf7d64676ced0216d01184e10d857b840b66b8e30f69cc81d37fa22fa72b993919571d88afa04e0c66648d1096eb1b13d3797b5d50815bc3e77c2ded7e78df3583b3d533593a75a28b313cbb969323587e14ad5ee5b5370b567da93eb649a18ca57397aff5e39738a659f83db71bcce7ce375a3fc4c30645f5399d5b6f4deb1d22bdc4d77a8de5e7b66743b15c1adb56d5a06242e0b1b7473a1e6de4a73855149c004ae01d69bff9ce39858185665a83cdf281bcf2f1a259e2942a7db06e3769aba6bdbe96857797aafba44d50542699f7d29f5b125462143265963d40b444f55581166cca03755e8cb8e3b0bd37a219a8a8d56a66bd86de675bfef19e233e83c134a0b6c6a47d524ca9d76f20af1d4f4a1b1bc7ee2de2d5fcaaa55cb25dfafe53416fdacbeb79db513b5eb092bf76466aa79b3d40ca276de3613409e1d98430b2cdcc5ea78b99b6ac78d2ed38878533fa794e60e0b4cf285d055771d0ae50ed78911b799231d98019cb2fa9e7a35411d7736b34b981d898ddc9c4f1c75e8c3c097d298b789386bd875ee88a94e229ccbdbc9f613b3df4bf1179981acebc467ff524077caa52a46db37f068e70524ab668b126f7cc9cbd8822e12af81793902da48bef9b63baa7417ad52ee5bc25a2f38e777ac7bd44f3a9c1e2eb9bb3aec2286e17b8ade664e11411f631f81149b156556082fe0f1f690f52a42917cb5ee8c5c646dbafa43f895af26c3730d427cbeabd8ed2a2ff315b8ddc1fac5dbf6e34cbcda9858d5d4b5867759f9501f17a3d997a3605cb9310a47e6ce2af1b66ac5c35ea5381525664de961e133e5acb477e46cf758cfa3a1593f6b3ca84ca7902ef9ede1e4111f309fba5ef22d6e5b97c4f51cf63d31bc7a57550de2919eb9c189b9ade3eb62c2e6c8a7739d03d1fd407bd8cf3eca4c5ea0910f6caf05cc9a68b15f73d515f14c69efbccc9ec047ed52712f34518fea0f7de8b39168c76bb35e1aaa9dcf00370364be9bf45d2d77fd62e8abb8ceeac877163e76e3f163df9d89c6a098cd87e650d031bef3ecc360743dc0a71bf7bcfd032c1fe2c9";
const Z_RLE: &str = "7801edc1010d0030100321dbe3d4bf8e258537333333df932449922449922449922449922449922449920e785ad924";
const KEY_VEC: [u32; 44] = [0x9f767c45, 0x4164d838, 0xbde5c098, 0x5bc8fbbd, 0xcb91ce37, 0xb0c11fde, 0xf1446beb, 0xd76d4331, 0xbd69fe28, 0xa6eb8c9f, 0xec1d7da1, 0x87b0b124, 0x076ce2ee, 0xd7210dfe, 0x77330bda, 0xc6a53877, 0xf17fd375, 0x3fc1ea36, 0xa6233254, 0x0d464139, 0xe6a16a3b, 0x2827688d, 0x1cfb10f6, 0x5f2dd97f, 0x7814e8a3, 0xde527101, 0x3f1f65a9, 0x617959ce, 0x8b33e969, 0x1a1afe86, 0x92edcf44, 0x3fd42359, 0x035b7398, 0xbb2edb21, 0x377b9aa3, 0x687c966d, 0x478c281d, 0x2e9c82b1, 0xea959c21, 0xde11cc9d, 0xc4069545, 0x63b229f1, 0x28dbd25e, 0xc30d8b76];
const RC6_PLAIN: &[u8] = b"RC6-CFB1 test vector \x00\x01\x02\xff";
const RC6_CT: &str = "239be92ff5fa7adfb4563f6b4463da37fa87b5cb9b1843dbe610555f464139937392dfaa1ace21419f06dd4a2be622477a3f732139782100d9dea3b643054ea5f3261c703bc3719eaa0bac";

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn lcg(n: usize) -> Vec<u8> {
    let mut x: u64 = 12345;
    (0..n)
        .map(|_| {
            x = (x * 1103515245 + 12345) & 0x7fffffff;
            b"ab cd!\n0123"[((x >> 16) % 11) as usize]
        })
        .collect()
}

fn block_type(z: &[u8]) -> u8 {
    (z[2] >> 1) & 3
}

fn adler(d: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in d {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// zlib stream made only of stored blocks (no compressor needed).
fn zlib_stored(d: &[u8]) -> Vec<u8> {
    let mut o = vec![0x78, 0x9C];
    let chunks: Vec<&[u8]> = if d.is_empty() { vec![&d[..]] } else { d.chunks(60000).collect() };
    for (i, c) in chunks.iter().enumerate() {
        o.push((i == chunks.len() - 1) as u8);
        o.extend((c.len() as u16).to_le_bytes());
        o.extend((!(c.len() as u16)).to_le_bytes());
        o.extend_from_slice(c);
    }
    o.extend(adler(d).to_be_bytes());
    o
}

#[test]
fn inflate_vectors_all_block_types() {
    let cases: Vec<(&str, Vec<u8>, u8)> = vec![
        (Z_STORED, b"hello stored block".to_vec(), 0),
        (Z_PATTERN_FIXED, b"ABC".repeat(300), 1),
        (Z_LCG_DYNAMIC, lcg(3000), 2),
        (Z_LCG_LEVEL1, lcg(2000), 255),
    ];
    for (z, want, bt) in cases {
        let z = unhex(z);
        if bt != 255 {
            assert_eq!(block_type(&z), bt);
        }
        let mut with_tail = z.clone();
        with_tail.extend([1, 2, 3]);
        let r = fz::zlib_inflate(&with_tail).unwrap();
        assert_eq!(r.data, want);
        assert_eq!(r.consumed, z.len());
        assert!(r.complete);
    }
    let mut rle = b"x".repeat(2000);
    rle.extend(b"yz".repeat(50));
    assert_eq!(fz::zlib_inflate(&unhex(Z_RLE)).unwrap().data, rle);
}

#[test]
fn inflate_errors_and_truncation_never_panic() {
    let z = unhex(Z_LCG_DYNAMIC);
    // truncated: partial output, flagged incomplete
    for cut in [0usize, 1, 2, 3, 10, z.len() / 2, z.len() - 1] {
        let r = fz::zlib_inflate(&z[..cut]).unwrap();
        assert!(!r.complete);
        assert!(r.data.len() <= 3000);
    }
    // bad adler
    let mut bad = z.clone();
    let n = bad.len();
    bad[n - 1] ^= 1;
    assert!(fz::zlib_inflate(&bad).is_err());
    // bad header
    assert!(fz::zlib_inflate(&[0x12, 0x34, 0, 0]).is_err());
    // bit flips anywhere: Ok or Err, never a panic
    for i in 0..z.len() {
        let mut c = z.clone();
        c[i] ^= 0x55;
        let _ = fz::zlib_inflate(&c);
    }
}

#[test]
fn rc6_python_vector_and_roundtrip() {
    let mut ct = unhex(RC6_CT);
    let plain = RC6_PLAIN.repeat(3);
    assert_eq!(ct.len(), plain.len());
    fz::rc6_decode(&mut ct, &KEY_VEC).unwrap();
    assert_eq!(ct, plain);

    let mut buf: Vec<u8> = (0..1000u32).map(|i| (i * 31 % 251) as u8).collect();
    let orig = buf.clone();
    fz::rc6_encrypt(&mut buf, &KEY_VEC).unwrap();
    assert_ne!(buf, orig);
    fz::rc6_decode(&mut buf, &KEY_VEC).unwrap();
    assert_eq!(buf, orig);
    assert!(fz::rc6_decode(&mut buf, &KEY_VEC[..43]).is_err());
}

fn parity_ok_key() -> Vec<u32> {
    let mut k: Vec<u32> = (0..44u32).map(|i| i.wrapping_mul(0x9E3779B1) ^ 0xA5A5_1234).collect();
    for (i, w) in k.iter_mut().enumerate() {
        let mut t = *w;
        t ^= t >> 16;
        t ^= t >> 8;
        t ^= t >> 4;
        t ^= t >> 2;
        t ^= t >> 1;
        if ((!t) & 1) as u8 != fz::RC6_PARITY[i] {
            *w ^= 1;
        }
    }
    k
}

#[test]
fn key_validation() {
    assert!(fz::validate_key(&KEY_VEC));
    let k = parity_ok_key();
    assert!(fz::validate_key(&k));
    for i in [0usize, 7, 43] {
        let mut b = k.clone();
        b[i] ^= 1 << 13;
        assert!(!fz::validate_key(&b));
    }
    assert!(!fz::validate_key(&k[..43]));
    assert!(!fz::validate_key(&[]));
}

#[test]
fn key_text_rules() {
    let words: Vec<String> = (0..44).map(|i| format!("0x{:x}", i + 1)).collect();
    let t = format!("# comment\n{}\n", words.join(", "));
    let k = fz::parse_key_text(&t).unwrap();
    assert_eq!(k[0], 1);
    assert_eq!(k[43], 44);
    assert!(fz::parse_key_text("1 2 3").is_none());
    let neg = vec!["-1"; 44].join(" ");
    assert_eq!(fz::parse_key_text(&neg).unwrap()[0], 0xFFFF_FFFF);
    let big = vec!["123456789abcdef01"; 44].join(";");
    assert_eq!(fz::parse_key_text(&big).unwrap()[0], 0x89abcdef01u64 as u32);
}

const EXTRACTA: &str = "A!UNIT!mils!\nS!mils!\n\
A!REFDES!COMP_INSERTION_CODE!SYM_NAME!SYM_MIRROR!SYM_ROTATE!SYM_X!SYM_Y!\n\
S!R1!!RES!NO!90!1000!2000!\n\
S!C2!!CAP!YES!0!3000!2000!\n\
S!U3!!QFP!NO!0!5000,5!2000!\n\
A!NET_NAME!REFDES!PIN_NUMBER!PIN_NAME!PIN_X!PIN_Y!\n\
S!GND!R1!1!1!1000!1025!\n\
S!VCC!R1!2!2!1000!975!\n\
S!GND!C2!1!1!2975!2000!\n\
S!!C2!2!2!3025!2000!\n\
S!SIG!U3!0!0!5000!2000!\n\
S!SIG2!U3!0!0!5100!2000!\n\
S!X!HDR1!1!1!10!20!\n\
A!SYM_NAME!REFDES!GRAPHIC_DATA_NAME!GRAPHIC_DATA_1!GRAPHIC_DATA_2!GRAPHIC_DATA_3!GRAPHIC_DATA_4!GRAPHIC_DATA_5!GRAPHIC_DATA_6!GRAPHIC_DATA_7!SUBCLASS!\n\
S!S!R1!RECTANGLE!970!990!1030!1010!!!!PLACE_BOUND_TOP!\n";

fn fz_file(text: &str, descr: Option<&str>) -> Vec<u8> {
    let mut v = (text.len() as u32).to_le_bytes().to_vec();
    v.extend(zlib_stored(text.as_bytes()));
    if let Some(d) = descr {
        let mut blk = vec![0u8; 4];
        blk.extend((d.len() as u32).to_le_bytes());
        blk.extend(zlib_stored(d.as_bytes()));
        v.extend(&blk);
        v.extend((blk.len() as u32).to_le_bytes());
    }
    v
}

#[test]
fn asrock_style_parse() {
    let b = fz::parse_bytes(&fz_file(EXTRACTA, None), "t.fz", None).unwrap();
    assert_eq!(b.components.len(), 4); // R1 C2 U3 + synthesised HDR1
    let r1 = &b.components[0];
    assert_eq!((r1.refdes.as_str(), r1.layer, r1.pin_count), ("R1", Layer::Top, 2));
    assert_eq!((r1.x, r1.y, r1.rot), (1000.0, 2000.0, 90.0));
    let p = b.comp_pins(r1);
    assert!((p[0].x - 1000.0).abs() < 1e-9 && (p[0].y - 1025.0).abs() < 1e-9);
    assert_eq!(p[0].name, "1");
    assert_eq!(b.nets[p[0].net as usize], "GND");
    assert_eq!(b.components[1].layer, Layer::Bottom);
    assert_eq!(b.comp_pins(&b.components[1])[1].net, NO_NET);
    // duplicate pin numbers inside one part are renumbered 1..N
    let u3 = b.comp_pins(&b.components[2]);
    assert_eq!((u3[0].name.as_str(), u3[1].name.as_str()), ("1", "2"));
    // comma decimal separator
    assert_eq!(b.components[2].x, 5000.5);
    let h = &b.components[3];
    assert_eq!((h.refdes.as_str(), h.device.as_str(), h.pin_count), ("HDR1", "HDR1", 1));
    assert!(r1.local_bbox.is_some());
}

#[test]
fn description_block_props() {
    let d = "TITLE\nPARTNUMBER\tDESCRIPTION\tQTY\tLOCATION\n12-1\tRes 10k\t1\tR1\nsALT9\tAlt res\n";
    let p = fz::parse_full(&fz_file(EXTRACTA, Some(d)), "t.fz", None).unwrap();
    let r1 = &p.props[0];
    assert_eq!(r1[0], ("description".to_string(), "Res 10k".to_string()));
    assert_eq!(r1[1], ("part_number".to_string(), "12-1".to_string()));
    assert_eq!(r1[2], ("alternate 1".to_string(), "ALT9  Alt res".to_string()));
    assert_eq!(r1[3], ("outline".to_string(), "place bound".to_string()));
    assert!(p.props[1].is_empty());
    // a garbage description never fails the parse
    let mut f = fz_file(EXTRACTA, Some("x"));
    let n = f.len();
    f[n - 8] ^= 0xFF;
    assert!(fz::parse_bytes(&f, "t.fz", None).is_ok());
}

#[test]
fn asus_style_encrypted_roundtrip_and_errors() {
    let asus = EXTRACTA.replace(
        "A!REFDES!COMP_INSERTION_CODE!SYM_NAME!SYM_MIRROR!SYM_ROTATE!SYM_X!SYM_Y!",
        "A!REFDES!COMP_INSERTION_CODE!SYM_NAME!SYM_MIRROR!SYM_ROTATE!",
    )
    .replace("!1000!2000!\n", "!\n")
    .replace("!3000!2000!\n", "!\n")
    .replace("!5000,5!2000!\n", "!\n");
    let mut f = fz_file(&asus, Some("PARTNUMBER\tDESCRIPTION\tQTY\tLOCATION\n1\td\t1\tU3\n"));
    let key = parity_ok_key();
    fz::rc6_encrypt(&mut f, &key).unwrap();
    assert!(!fz::is_plain_zlib(&f));
    let b = fz::parse_bytes(&f, "a.fz", Some(&key)).unwrap();
    // positions come from the pin centroid
    assert_eq!(b.components[0].refdes, "R1");
    assert!((b.components[0].x - 1000.0).abs() < 1e-9 && (b.components[0].y - 1000.0).abs() < 1e-9);

    // missing key: exact Python wording
    let e = fz::parse_bytes(&f, "a.fz", None).unwrap_err();
    assert_eq!(
        e,
        "a.fz: ASUS-style FZ file (RC6-encrypted body). This needs an FZKey (44 x 32-bit hex words). \
         Supply one via private/fz_key.txt, the FZ_KEY environment variable, or the key= argument \
         (the viewer prompts for it on open)."
    );
    assert_eq!(fz::parse_bytes(&f, "a.fz", Some(&key[..40])).unwrap_err(), e);
    // parity-invalid key
    let mut bad = key.clone();
    bad[3] ^= 1;
    let e = fz::parse_bytes(&f, "a.fz", Some(&bad)).unwrap_err();
    assert!(e.starts_with("a.fz: FZKey failed parity check"));
    // parity-valid but wrong key: decrypts to garbage -> zlib error, no panic
    let mut other2 = key.clone();
    other2[0] = key[0] ^ 3; // flips two bits: parity preserved
    assert!(fz::validate_key(&other2));
    assert!(fz::parse_bytes(&f, "a.fz", Some(&other2)).is_err());
}

#[test]
fn bad_input_returns_err() {
    assert_eq!(fz::parse_bytes(b"abc", "s.fz", None).unwrap_err(), "s.fz: file too short for FZ format");
    let f = fz_file(EXTRACTA, None);
    for cut in 0..f.len().min(200) {
        let _ = fz::parse_bytes(&f[..cut], "t.fz", None);
    }
    let mut g = f.clone();
    for i in (4..g.len()).step_by(7) {
        g[i] ^= 0xA5;
        let _ = fz::parse_bytes(&g, "t.fz", None);
    }
}
