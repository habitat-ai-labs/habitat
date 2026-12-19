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
    if let Some(uri) = args[3].strip_prefix("repos/fixture/shop/issues/") {
        let saved = dir.join("bot.json");
        if uri == "42/comments?per_page=100" || uri.starts_with("comments?since=") {
            let comment = fs::read_to_string(saved).unwrap_or_default();
            print!("[[{comment}]]");
        } else {
            assert_eq!(
                uri,
                if saved.exists() {
                    "comments/123"
                } else {
                    "42/comments"
                }
            );
            assert_eq!(args[5], if saved.exists() { "PATCH" } else { "POST" });
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).unwrap();
            let response=input.replacen('{',r#"{"id":123,"user":{"login":"github-actions[bot]"},"issue_url":"https://api.github.com/repos/fixture/shop/issues/42","#,1);
            fs::write(saved, &response).unwrap();
            print!("{response}");
        }
        return;
    }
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
