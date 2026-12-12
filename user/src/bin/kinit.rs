//! Native `kinit` — ZoldOS init stub.
//!
//! Enumerates `/etc/kinit.d`, sorts the regular `*.sh` scripts by name and
//! runs each one with `/bin/ksh`, waiting for it to finish before the next.
//! A failing script is reported but does not stop later scripts (init must
//! reach a usable system); the process exit status is non-zero if any
//! script failed.

#![no_std]
#![no_main]

use zoldrt::*;

const MAX_SCRIPTS: usize = 32;
const MAX_NAME: usize = 64;

fn print_path(path: &[u8]) {
    write_all(1, path);
}

fn collect_scripts(names: &mut [[u8; MAX_NAME]; MAX_SCRIPTS], lens: &mut [usize; MAX_SCRIPTS]) -> usize {
    let dirpath = b"/etc/kinit.d\0";
    let fd = open_read(dirpath);
    if fd < 0 {
        return 0;
    }
    let mut count = 0usize;
    let mut buffer = [0u8; 2048];
    'outer: loop {
        // SAFETY: `buffer` is a valid user range for the duration of the call.
        let read = unsafe {
            syscall(
                SYS_GETDENTS64,
                fd as u64,
                buffer.as_mut_ptr() as u64,
                buffer.len() as u64,
                0,
                0,
                0,
            )
        };
        if read <= 0 {
            break;
        }
        let data = &buffer[..read as usize];
        let mut offset = 0usize;
        while offset + 19 <= data.len() {
            let reclen = u16::from_le_bytes([data[offset + 16], data[offset + 17]]) as usize;
            if reclen == 0 || offset + reclen > data.len() {
                break;
            }
            let dtype = data[offset + 18];
            let name_start = offset + 19;
            let name_end = data[name_start..offset + reclen]
                .iter()
                .position(|&byte| byte == 0)
                .map(|pos| name_start + pos)
                .unwrap_or(offset + reclen);
            let name = &data[name_start..name_end];
            let is_script = dtype == 8
                && name.len() > 3
                && &name[name.len() - 3..] == b".sh"
                && name != b".sh";
            if is_script && count < MAX_SCRIPTS {
                let stored = name.len().min(MAX_NAME - 1);
                names[count][..stored].copy_from_slice(&name[..stored]);
                lens[count] = stored;
                count += 1;
                if count >= MAX_SCRIPTS {
                    break 'outer;
                }
            }
            offset += reclen;
        }
    }
    close(fd);

    // Insertion-free bubble sort on raw bytes (deterministic boot order).
    for i in 0..count {
        for j in (i + 1)..count {
            if names[j][..lens[j]] < names[i][..lens[i]] {
                let entry = names[i];
                let len_i = lens[i];
                let len_j = lens[j];
                names[i] = names[j];
                lens[i] = len_j;
                names[j] = entry;
                lens[j] = len_i;
            }
        }
    }
    count
}

#[no_mangle]
pub extern "C" fn _start_rust(_argc: u64, _argv: *const *const u8) -> ! {
    print("[kinit] ZoldOS init starting\n");

    let mut names = [[0u8; MAX_NAME]; MAX_SCRIPTS];
    let mut lens = [0usize; MAX_SCRIPTS];
    let count = collect_scripts(&mut names, &mut lens);

    if count == 0 {
        print("[kinit] no /etc/kinit.d/*.sh scripts; continuing\n");
        print("[kinit] startup complete\n");
        exit(0);
    }

    let mut failures = 0i32;
    for index in 0..count {
        let name = &names[index][..lens[index]];
        let mut path = [0u8; 256];
        let prefix = b"/etc/kinit.d/";
        let mut plen = 0usize;
        while plen < prefix.len() && plen < path.len() - 1 {
            path[plen] = prefix[plen];
            plen += 1;
        }
        let mut at = 0usize;
        while at < name.len() && plen < path.len() - 1 {
            path[plen] = name[at];
            plen += 1;
            at += 1;
        }
        path[plen] = 0;
        let path_text = core::str::from_utf8(&path[..plen]).unwrap_or("");
        let path_bytes = &path[..plen];

        print("[kinit] running ");
        print_path(path_bytes);
        print("\n");

        let pid = fork();
        if pid == 0 {
            let argv: [&str; 2] = ["/bin/ksh", path_text];
            let envp: [&str; 2] = ["PATH=/bin", "HOME=/"];
            let result = execve("/bin/ksh", &argv, &envp);
            let _ = result;
            eprint("[kinit] cannot exec /bin/ksh\n");
            exit(127);
        }
        if pid < 0 {
            eprint("[kinit] fork failed\n");
            failures += 1;
            continue;
        }
        let mut word = 0i32;
        let waited = wait_any(&mut word);
        if waited < 0 {
            eprint("[kinit] wait failed\n");
            failures += 1;
            continue;
        }
        let code = exit_code_of(word);
        if code != 0 {
            print("[kinit] script ");
            print_path(path_bytes);
            print(" failed with status ");
            let mut digits = [0u8; 12];
            let mut value = code as u64;
            let mut at = digits.len();
            if value == 0 {
                at -= 1;
                digits[at] = b'0';
            }
            while value > 0 {
                at -= 1;
                digits[at] = b'0' + (value % 10) as u8;
                value /= 10;
            }
            write_all(1, &digits[at..]);
            print("\n");
            failures += 1;
        }
    }

    print("[kinit] startup complete\n");
    exit(if failures == 0 { 0 } else { 1 })
}
