// Stand-in for gh in check_reliability.py. No network or credentials.
use std::{
    env, fs,
    io::{self, Read},
    path::Path,
};

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    assert_eq!(args[..3], ["api", "--hostname", "github.com"]);
    assert!(env::var_os("OPENROUTER_API_KEY").is_none());
    let dir = Path::new(".git");
    let path = dir.join("posted.json");
    let endpoint = args[3].strip_prefix("repos/fixture/shop/pulls/42").unwrap();
    match endpoint {
        "" => print!("{}", fs::read_to_string(dir.join("pr.json")).unwrap()),
        "/comments?per_page=100" => {
            assert_eq!(args[4..], ["--paginate", "--slurp"]);
            print!("{}", fs::read_to_string(dir.join("pages.json")).unwrap());
        }
        "/reviews" => {
            assert_eq!(args[4..], ["-X", "POST", "--input", "-"]);
            assert!(!path.exists(), "duplicate POST");
            let mut body = String::new();
            io::stdin().read_to_string(&mut body).unwrap();
            fs::write(path, body).unwrap();
            println!("{{}}");
        }
        _ => panic!("unexpected endpoint"),
    }
}
