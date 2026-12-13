// Host validation harness for `user/src/sha512crypt.rs`.
//
// It is compiled with plain `rustc` (std provides the allocator used by the
// `alloc` crate) and run by `scripts/test.sh`.  Two layers of checking:
//
//   1. Fixed vectors produced by `openssl passwd -6` (and Perl's `crypt`
//      for the empty password, which OpenSSL's CLI refuses to hash).
//   2. If `openssl`/`perl` are available, a live cross-check over a range
//      of password lengths that straddle the 64/128-byte block boundaries.
//
// Passwords are deliberately tested at lengths 63, 64, 65, 127, 128, 129 and
// 200 because the SHA-512 block size and the spec's step 9/10/16/20 loops all
// change behaviour around those boundaries.

extern crate alloc;

#[path = "../src/sha512crypt.rs"]
mod sha512crypt;

use std::process::Command;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn repeat(byte: u8, count: usize) -> Vec<u8> {
    vec![byte; count]
}

fn crypt_str(password: &[u8], salt: &[u8], rounds: u32) -> String {
    let mut out = [0u8; sha512crypt::CRYPT_MAX];
    let len = sha512crypt::crypt(password, salt, rounds, &mut out);
    String::from_utf8(out[..len].to_vec()).unwrap()
}

fn check_fixed() {
    assert_eq!(
        hex(&sha512crypt::hash(b"abc")),
        "ddaf35a193617abacc417349ae204131\
         12e6fa4e89a97ea20a9eeee64b55d39a\
         2192992a274fc1a836ba3c23a3feebbd\
         454d4423643ce80e2a9ac94fa54ca49f",
        "SHA-512(abc)"
    );

    let p65 = repeat(b'A', 65);
    let p128 = repeat(b'B', 128);
    let p129 = repeat(b'C', 129);
    let mut p200 = vec![b'x'; 47];
    p200.extend(repeat(b'Y', 47));
    p200.extend(repeat(b'z', 48));
    p200.extend(repeat(b'Q', 58));

    let cases: &[(&[u8], &[u8], u32, &str)] = &[
        (
            b"",
            b"emptysalt",
            5000,
            "$6$emptysalt$TrI.h19YNad.S.Xw2WEgON9ojBrkXYcCfZrEcOEa9k/Bp5Sw4dxhsyY0KdBJ5Vt2UbEFOMolXqrfnZHc1QRM..",
        ),
        (
            b"hello world",
            b"testsalt1234",
            5000,
            "$6$testsalt1234$IF4Wk5ALfG3H7Ym5L2EbscCtjQ96CWWd2o9lfKuVjLBBnQu3OWbl2gdsVnEOSXgG/.a65/y8n/8pNI5xDjdJF0",
        ),
        (
            b"password",
            b"saltstring",
            5000,
            "$6$saltstring$adDbXsJjcDlq2662QPgd.tkSOVmnG9Tt3oXl4HR60SusC3AGjirnDenVZp3DGwLwqy6iYKCzannhaX9DR72nN1",
        ),
        (
            b"a",
            b"abcdefghijklmnop",
            5000,
            "$6$abcdefghijklmnop$5IETrK7DfmBLCcDDd2uUkHSMDWAJF6Icsj01AxgOg03tQ1u38QhUaKCWDwYi/e/EJYW.XtfPCzI7EG7M7zlvZ.",
        ),
        (
            &p65,
            b"longpass",
            5000,
            "$6$longpass$Gd6gbJpIyUI7gtjpd8PnilLK2TyNyJrZOGe14SfUzYE9QZQyGJJyVDv3kXJCCwLYJjA5y7iK0x99wdixkZWr7.",
        ),
        (
            &p128,
            b"longpass",
            5000,
            "$6$longpass$uNTzH4fz6m8PY4GYydEwDpnU/rjQscwTVjnsnhGdeGpf0ME.33JmeMoEeEKNfPUsZOYjd01YgMyiWFDVi1rNm/",
        ),
        (
            &p129,
            b"longpass",
            5000,
            "$6$longpass$zrm4bt/vLNQqk5Vps6vVpUwoMsaUg8kb2St5830mfMwOvIF9/4GTqHieeRDxHFrqOoR9WBsziEj6Q0Uflb5uO/",
        ),
        (
            &p200,
            b"longpass",
            5000,
            "$6$longpass$2jb/JDX8c5L5prkFFxXkuup/r7AzHjme74G10zFH5uMdR9E4ZyXVBx6WDOEyAJwLWgIEUjx8neuWj/etIvl3R0",
        ),
        (
            b"password",
            b"abc",
            1000,
            "$6$rounds=1000$abc$vw5PRczzmm7dyJhZWNpaLcy/M.HywGlo.UsELxKYV/ZI4356.iT3zYgbwHVzPSnvkT2lVlMoWMoJdUSLcmUNg.",
        ),
        (
            b"password",
            b"abc",
            10000,
            "$6$rounds=10000$abc$FFe4rCnk6gyBHccJk6nknLlOomFJouQt7tGsrIqhSxZkckH0EzNRwJ09d5Bu7K6uskj0dHGEn4.JCKbVJC/gR0",
        ),
    ];

    for (password, salt, rounds, expected) in cases {
        let got = crypt_str(password, salt, *rounds);
        assert_eq!(
            got, *expected,
            "crypt(password_len={}, salt={:?}, rounds={})",
            password.len(),
            String::from_utf8_lossy(salt),
            rounds
        );
        println!(
            "ok  len={:<3} rounds={:<5} {}",
            password.len(),
            rounds,
            &got[..got.len().min(20)]
        );
    }

    // verify() must accept the stored hash, reject a wrong password, and
    // reject a tampered digest.  A stored `rounds=5000` is accepted even
    // though crypt() omits the redundant prefix.
    for (password, _salt, _rounds, expected) in cases {
        assert!(
            sha512crypt::verify(password, expected.as_bytes()),
            "verify rejected the correct password (len {})",
            password.len()
        );
        let mut wrong = password.to_vec();
        wrong.push(b'x');
        assert!(
            !sha512crypt::verify(&wrong, expected.as_bytes()),
            "verify accepted a wrong password (len {})",
            password.len()
        );
        let mut tampered = expected.as_bytes().to_vec();
        let last = tampered.len() - 1;
        tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
        assert!(
            !sha512crypt::verify(password, &tampered),
            "verify accepted a tampered digest (len {})",
            password.len()
        );
    }
    let explicit_5000 = "$6$rounds=5000$testsalt1234$IF4Wk5ALfG3H7Ym5L2EbscCtjQ96CWWd2o9lfKuVjLBBnQu3OWbl2gdsVnEOSXgG/.a65/y8n/8pNI5xDjdJF0";
    assert!(sha512crypt::verify(b"hello world", explicit_5000.as_bytes()));
    assert!(!sha512crypt::verify(b"hello world", b"!"));
    assert!(!sha512crypt::verify(b"hello world", b"*"));
    assert!(!sha512crypt::verify(b"hello world", b"$6$salt$short"));
    assert!(!sha512crypt::verify(b"hello world", b"$5$salt$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    assert!(!sha512crypt::verify(b"hello world", b"$6$rounds=abc$salt$"));
    println!("ok  verify accept/reject/locked/tampered");
}

/// Compare against the host's `crypt(3)` via `openssl`/`perl`, when present.
fn check_host(openssl: bool) {
    let lengths = [0usize, 1, 63, 64, 65, 127, 128, 129, 200];
    let salt = "live2357";
    for length in lengths {
        let password = vec![b'k'; length];
        let expected = if length == 0 || !openssl {
            // OpenSSL's CLI rejects an empty password; Perl's crypt(3) does
            // not, and it uses the same libc implementation as openssl.
            // Single-quote the salt so Perl does not treat `$6` as a capture
            // variable and interpolate it away.
            let script = format!(
                "print crypt(\"{}\", '$6${salt}'), \"\\n\"",
                "k".repeat(length)
            );
            match Command::new("perl").arg("-e").arg(&script).output() {
                Ok(output) if output.status.success() => {
                    String::from_utf8_lossy(&output.stdout).trim().to_string()
                }
                _ => {
                    println!("skip live check: perl unavailable");
                    return;
                }
            }
        } else {
            match Command::new("openssl")
                .args(["passwd", "-6", "-salt", salt])
                .arg(String::from_utf8_lossy(&password).as_ref())
                .output()
            {
                Ok(output) if output.status.success() => {
                    String::from_utf8_lossy(&output.stdout).trim().to_string()
                }
                Ok(output) => {
                    println!(
                        "skip live check at len={length}: openssl said {:?}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    );
                    return;
                }
                Err(_) => {
                    println!("skip live check: openssl unavailable");
                    return;
                }
            }
        };
        let got = crypt_str(&password, salt.as_bytes(), 5000);
        assert_eq!(got, expected, "live cross-check at password length {length}");
        println!("ok  live len={length}");
    }
}

fn main() {
    check_fixed();
    let openssl = Command::new("openssl")
        .args(["passwd", "-6", "-salt", "probe", "probe"])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false);
    check_host(openssl);
    println!("SHA-512-crypt: all vectors OK");
}
