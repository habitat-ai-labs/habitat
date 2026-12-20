//! Retry transport failures only. A completed test, including a failing
//! assertion, is final. Never interpret untrusted guest text as a retry hint.
use super::{Result, Step};
use habitat_bodies::BodyError;
use serde::Serialize;
use std::{error::Error, io::ErrorKind, time::Duration};

#[derive(Debug, Serialize)]
pub(super) struct Attempt {
    side: &'static str,
    number: u8,
    outcome: &'static str,
    error: Option<String>,
}

fn transient(err: &(dyn Error + 'static)) -> bool {
    match err.downcast_ref::<BodyError>() {
        Some(BodyError::Io(e)) => matches!(
            e.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
                | ErrorKind::Interrupted
                | ErrorKind::ConnectionRefused
        ),
        Some(BodyError::Unavailable(message)) => message == "the VM closed the connection",
        _ => false,
    }
}

pub(super) fn execute(
    side: &'static str,
    retries: u8,
    attempts: &mut Vec<Attempt>,
    steps: &mut Vec<Step>,
    mut run: impl FnMut(u8, &mut Vec<Step>) -> Result<bool>,
) -> Result<bool> {
    let mut number = 1;
    loop {
        steps.clear();
        let result = run(number, steps);
        let retry = number <= retries && result.as_ref().is_err_and(|e| transient(e.as_ref()));
        attempts.push(Attempt {
            side,
            number,
            outcome: match &result {
                Ok(true) => "passed",
                Ok(false) => "failed",
                Err(_) if retry => "retrying",
                Err(_) => "error",
            },
            error: result.as_ref().err().map(ToString::to_string),
        });
        if !retry {
            return result;
        }
        println!(
            "VM connection interrupted ({side}). Retrying in a fresh VM ({number}/{retries})."
        );
        std::thread::sleep(Duration::from_millis(250 << (number - 1)));
        number += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retries_only_transport_errors_and_keeps_final_steps() {
        let mut attempts = vec![];
        let mut steps = vec![];
        let ran = execute("after", 2, &mut attempts, &mut steps, |n, steps| {
            assert!(steps.is_empty());
            if n == 1 {
                steps.push(Step::cache("miss"));
                return Err(BodyError::Io(ErrorKind::ConnectionReset.into()).into());
            }
            Ok(false)
        })
        .unwrap();
        assert!(!ran);
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].outcome, "retrying");
        assert_eq!(attempts[1].outcome, "failed");
        assert!(steps.is_empty());
        for err in [
            BodyError::Guest("the VM closed the connection".into()),
            BodyError::Unavailable("missing image".into()),
            BodyError::Io(ErrorKind::TimedOut.into()),
        ] {
            assert!(!transient(&err));
        }
    }

    #[test]
    fn transport_retries_are_bounded() {
        for retries in [0, 1] {
            let mut attempts = vec![];
            let result = execute("before", retries, &mut attempts, &mut vec![], |_, _| {
                Err(BodyError::Unavailable("the VM closed the connection".into()).into())
            });
            assert!(result.is_err());
            assert_eq!(attempts.len(), retries as usize + 1);
            assert_eq!(attempts.last().unwrap().outcome, "error");
        }
    }
}
