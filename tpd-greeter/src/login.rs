//! The greeter's side of a greetd login: ask for a user name, answer whatever PAM asks, then
//! start the session. Info and error messages are shown and acknowledged; a failed attempt asks
//! for the answer again without re-entering the user name.

use anyhow::Result;
use greetd_ipc::{AuthMessageType, ErrorType, Request, Response};

/// One request/response exchange with greetd (or tpd speaking its protocol).
pub trait Transport {
    fn request(&mut self, request: Request) -> Result<Response>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    /// Typing the user name.
    Username,
    /// Typing the answer to a PAM prompt.
    Answer { prompt: String, secret: bool },
    /// The session was started: the greeter exits.
    Done,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    Info(String),
    Error(String),
}

pub struct Login<T: Transport> {
    transport: T,
    pub username: String,
    pub input: String,
    pub stage: Stage,
    pub note: Option<Note>,
}

impl<T: Transport> Login<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            username: String::new(),
            input: String::new(),
            stage: Stage::Username,
            note: None,
        }
    }

    /// Enter: submit the user name or the answer.
    pub fn submit(&mut self) -> Result<()> {
        let response = match &self.stage {
            Stage::Username if self.username.is_empty() => return Ok(()),
            Stage::Username => {
                self.note = None;
                self.transport.request(Request::CreateSession {
                    username: self.username.clone(),
                })?
            }
            Stage::Answer { .. } => {
                let answer = std::mem::take(&mut self.input);
                self.transport
                    .request(Request::PostAuthMessageResponse { response: Some(answer) })?
            }
            Stage::Done => return Ok(()),
        };
        self.follow(response)
    }

    /// Escape: back to the user name.
    pub fn cancel(&mut self) -> Result<()> {
        if matches!(self.stage, Stage::Answer { .. }) {
            self.transport.request(Request::CancelSession)?;
        }
        self.stage = Stage::Username;
        self.input.clear();
        Ok(())
    }

    fn follow(&mut self, mut response: Response) -> Result<()> {
        loop {
            response = match response {
                Response::AuthMessage {
                    auth_message_type,
                    auth_message,
                } => match auth_message_type {
                    AuthMessageType::Secret | AuthMessageType::Visible => {
                        let secret = matches!(auth_message_type, AuthMessageType::Secret);
                        self.stage = Stage::Answer {
                            prompt: auth_message.trim().to_owned(),
                            secret,
                        };
                        self.input.clear();
                        return Ok(());
                    }
                    AuthMessageType::Info | AuthMessageType::Error => {
                        self.note = Some(match auth_message_type {
                            AuthMessageType::Info => Note::Info(auth_message),
                            _ => Note::Error(auth_message),
                        });
                        self.transport
                            .request(Request::PostAuthMessageResponse { response: None })?
                    }
                },
                Response::Success if self.stage == Stage::Done => return Ok(()),
                Response::Success => {
                    // Authenticated: start the desktop session (tpd runs its own session programs).
                    self.stage = Stage::Done;
                    self.transport.request(Request::StartSession {
                        cmd: Vec::new(),
                        env: Vec::new(),
                    })?
                }
                Response::Error {
                    error_type,
                    description,
                } => {
                    let failed_login = matches!(error_type, ErrorType::AuthError);
                    // A wrong answer asks again for the same user. A login refused before any
                    // prompt (an unknown user) would be refused again: back to the user name.
                    let retry = failed_login && matches!(self.stage, Stage::Answer { .. });
                    self.note = Some(Note::Error(if failed_login {
                        "Login incorrect".to_owned()
                    } else {
                        description
                    }));
                    self.stage = Stage::Username;
                    self.input.clear();
                    if !retry {
                        return Ok(());
                    }
                    // greetd ends the session on errors.
                    self.transport.request(Request::CreateSession {
                        username: self.username.clone(),
                    })?
                }
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// Replies in order and records what the greeter sent.
    struct Script {
        replies: VecDeque<Response>,
        sent: Vec<String>,
    }

    impl Transport for Script {
        fn request(&mut self, request: Request) -> Result<Response> {
            self.sent.push(serde_json::to_string(&request)?);
            Ok(self.replies.pop_front().expect("unexpected request"))
        }
    }

    fn prompt(text: &str) -> Response {
        Response::AuthMessage {
            auth_message_type: AuthMessageType::Secret,
            auth_message: text.to_owned(),
        }
    }

    fn login(replies: Vec<Response>) -> Login<Script> {
        let mut login = Login::new(Script {
            replies: replies.into(),
            sent: Vec::new(),
        });
        login.username = "emiel".into();
        login
    }

    #[test]
    fn password_login_starts_the_session() {
        let mut login = login(vec![prompt("Password:"), Response::Success, Response::Success]);
        login.submit().unwrap();
        assert_eq!(
            login.stage,
            Stage::Answer {
                prompt: "Password:".into(),
                secret: true
            }
        );
        login.input = "hunter2".into();
        login.submit().unwrap();
        assert_eq!(login.stage, Stage::Done);
        assert!(login.input.is_empty());
        let sent = &login.transport.sent;
        assert!(sent[0].contains("\"create_session\"") && sent[0].contains("emiel"));
        assert!(sent[1].contains("\"post_auth_message_response\"") && sent[1].contains("hunter2"));
        assert!(sent[2].contains("\"start_session\""));
    }

    #[test]
    fn wrong_password_asks_again_for_the_same_user() {
        let failed = Response::Error {
            error_type: ErrorType::AuthError,
            description: "authentication error".into(),
        };
        let mut login = login(vec![prompt("Password:"), failed, prompt("Password:")]);
        login.submit().unwrap();
        login.input = "wrong".into();
        login.submit().unwrap();
        assert_eq!(login.note, Some(Note::Error("Login incorrect".into())));
        assert_eq!(
            login.stage,
            Stage::Answer {
                prompt: "Password:".into(),
                secret: true
            }
        );
        assert!(login.transport.sent[2].contains("\"create_session\""));
    }

    #[test]
    fn info_messages_are_acknowledged_and_shown() {
        let info = Response::AuthMessage {
            auth_message_type: AuthMessageType::Info,
            auth_message: "Welcome".into(),
        };
        let mut login = login(vec![info, prompt("Password:")]);
        login.submit().unwrap();
        assert_eq!(login.note, Some(Note::Info("Welcome".into())));
        assert!(login.transport.sent[1].contains("\"response\":null"));
        assert!(matches!(login.stage, Stage::Answer { .. }));
    }

    #[test]
    fn other_errors_return_to_the_user_name() {
        let error = Response::Error {
            error_type: ErrorType::Error,
            description: "unknown user nobody2".into(),
        };
        let mut login = login(vec![error]);
        login.submit().unwrap();
        assert_eq!(login.stage, Stage::Username);
        assert_eq!(login.note, Some(Note::Error("unknown user nobody2".into())));
        assert_eq!(login.transport.sent.len(), 1);
    }

    /// tpd-session refuses an unknown user before any prompt: one attempt, not a retry loop.
    #[test]
    fn login_refused_before_a_prompt_is_not_retried() {
        let failed = Response::Error {
            error_type: ErrorType::AuthError,
            description: "unknown user tpdtest".into(),
        };
        let mut login = login(vec![failed]);
        login.submit().unwrap();
        assert_eq!(login.stage, Stage::Username);
        assert_eq!(login.note, Some(Note::Error("Login incorrect".into())));
        assert_eq!(login.transport.sent.len(), 1);
    }
}
