//! JSON-RPC 2.0のメッセージと、LSPの `Content-Length` フレーミング。

use std::ops::Range;

use serde_json::{Map, Value};

/// 本文の前に置くヘッダの大きさの上限。超えても区切りがなければ、ヘッダではない出力として捨てる。
const HEADER_LIMIT: usize = 8 * 1024;
/// ヘッダではない出力を捨てるときに残す末尾の長さ。次のヘッダの先頭が含まれることがある。
const HEADER_TAIL: usize = 128;
/// 1件の本文の大きさの上限。壊れたヘッダの値で、メモリを確保し続けないようにする。
const BODY_LIMIT: usize = 64 * 1024 * 1024;
const HEADER_END: &[u8] = b"\r\n\r\n";
const LENGTH_NAME: &str = "content-length";

/// リクエストの識別子。応答は同じ値を返す。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum JsonRpcId {
    Number(i64),
    String(String),
}

/// 失敗を知らせる応答の内容。
#[derive(Debug, Clone, PartialEq)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl JsonRpcError {
    /// 対応していないメソッド。
    pub const METHOD_NOT_FOUND: i64 = -32601;
}

#[derive(Debug, Clone, PartialEq)]
pub enum JsonRpcMessage {
    Request {
        id: JsonRpcId,
        method: String,
        params: Option<Value>,
    },
    Response {
        /// 相手がリクエストの識別子を読み取れなかった場合は `None`。
        id: Option<JsonRpcId>,
        result: Result<Value, JsonRpcError>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
}

impl JsonRpcMessage {
    /// フレーミングを外した本文を解釈する。
    pub fn parse(body: &[u8]) -> Result<Self, String> {
        let value: Value = serde_json::from_slice(body).map_err(|err| err.to_string())?;
        let Value::Object(mut object) = value else {
            return Err("a message must be an object".to_string());
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err("jsonrpc must be \"2.0\"".to_string());
        }
        let raw_id = object.remove("id");
        let has_id = raw_id.is_some();
        let id = match raw_id {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) => Some(JsonRpcId::String(id)),
            Some(id) => Some(JsonRpcId::Number(
                id.as_i64()
                    .ok_or("an id must be an integer or a string".to_string())?,
            )),
        };
        if let Some(method) = object.remove("method") {
            let Value::String(method) = method else {
                return Err("a method must be a string".to_string());
            };
            let params = object.remove("params");
            return Ok(match id {
                Some(id) => Self::Request { id, method, params },
                None => Self::Notification { method, params },
            });
        }
        if !has_id {
            return Err("a response needs an id".to_string());
        }
        let result = match (object.remove("result"), object.remove("error")) {
            (Some(result), None) => Ok(result),
            (None, Some(error)) => Err(parse_error(&error)?),
            _ => return Err("a response needs either a result or an error".to_string()),
        };
        Ok(Self::Response { id, result })
    }

    /// `Content-Length` のヘッダを付けた、送信するバイト列。
    pub fn encode(&self) -> Vec<u8> {
        encode_frame(self.to_value().to_string().as_bytes())
    }

    fn to_value(&self) -> Value {
        let mut object = Map::new();
        object.insert("jsonrpc".to_string(), "2.0".into());
        let id_value = |id: &JsonRpcId| match id {
            JsonRpcId::Number(number) => Value::from(*number),
            JsonRpcId::String(text) => Value::from(text.as_str()),
        };
        match self {
            Self::Request { id, method, params } => {
                object.insert("id".to_string(), id_value(id));
                object.insert("method".to_string(), method.as_str().into());
                if let Some(params) = params {
                    object.insert("params".to_string(), params.clone());
                }
            }
            Self::Notification { method, params } => {
                object.insert("method".to_string(), method.as_str().into());
                if let Some(params) = params {
                    object.insert("params".to_string(), params.clone());
                }
            }
            Self::Response { id, result } => {
                object.insert("id".to_string(), id.as_ref().map_or(Value::Null, id_value));
                match result {
                    Ok(result) => {
                        object.insert("result".to_string(), result.clone());
                    }
                    Err(error) => {
                        let mut body = Map::new();
                        body.insert("code".to_string(), error.code.into());
                        body.insert("message".to_string(), error.message.as_str().into());
                        if let Some(data) = &error.data {
                            body.insert("data".to_string(), data.clone());
                        }
                        object.insert("error".to_string(), Value::Object(body));
                    }
                }
            }
        }
        Value::Object(object)
    }
}

fn parse_error(error: &Value) -> Result<JsonRpcError, String> {
    let code = error.get("code").and_then(Value::as_i64);
    let message = error.get("message").and_then(Value::as_str);
    let (Some(code), Some(message)) = (code, message) else {
        return Err("an error needs an integer code and a string message".to_string());
    };
    Ok(JsonRpcError {
        code,
        message: message.to_string(),
        data: error.get("data").cloned(),
    })
}

/// 本文に `Content-Length` のヘッダを付ける。長さはバイト数。
pub fn encode_frame(body: &[u8]) -> Vec<u8> {
    let mut frame = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    frame.extend_from_slice(body);
    frame
}

/// 任意の位置で分割して届くバイト列から、本文を取り出す。
///
/// `Content-Length` を読み取れないヘッダと、ヘッダではない出力は読み飛ばす。
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buffer: Vec<u8>,
}

impl FrameDecoder {
    /// `chunk` を追加し、そろった本文を届いた順に返す。
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buffer.extend_from_slice(chunk);
        let mut bodies = Vec::new();
        let mut consumed = 0;
        loop {
            match next_frame(&self.buffer[consumed..]) {
                Step::Body { range, length } => {
                    bodies.push(self.buffer[consumed + range.start..consumed + range.end].to_vec());
                    consumed += length;
                }
                Step::Skip(length) => consumed += length,
                Step::Incomplete => break,
            }
        }
        self.buffer.drain(..consumed);
        bodies
    }
}

enum Step {
    /// `range` が本文で、先頭から `length` バイトを使う。
    Body { range: Range<usize>, length: usize },
    /// 先頭の指定した長さを捨てる。
    Skip(usize),
    /// 続きが必要。
    Incomplete,
}

fn next_frame(input: &[u8]) -> Step {
    let Some(end) = input
        .windows(HEADER_END.len())
        .position(|window| window == HEADER_END)
    else {
        return if input.len() > HEADER_LIMIT {
            Step::Skip(input.len() - HEADER_TAIL)
        } else {
            Step::Incomplete
        };
    };
    let start = end + HEADER_END.len();
    match content_length(&input[..end]) {
        Some(length) if input.len() - start >= length => Step::Body {
            range: start..start + length,
            length: start + length,
        },
        Some(_) => Step::Incomplete,
        None => Step::Skip(start),
    }
}

/// ヘッダの `Content-Length`。行ごとに項目名で判定する。
///
/// 項目の行がない場合に限り、行の途中の項目を読む。改行で終わらない出力が直前にあると、次の
/// ヘッダと同じ行になり、読み飛ばすと以降の位置もずれるためである。
fn content_length(header: &[u8]) -> Option<usize> {
    let header = String::from_utf8_lossy(header);
    let find = |value_of: fn(&str) -> Option<&str>| {
        header.split('\n').find_map(|line| {
            let value = value_of(line.trim_end_matches('\r'))?;
            let length: usize = value.trim().parse().ok()?;
            (length <= BODY_LIMIT).then_some(length)
        })
    };
    find(field_value).or_else(|| find(glued_value))
}

/// `line` が `Content-Length` の項目なら、その値。
fn field_value(line: &str) -> Option<&str> {
    let (name, value) = line.split_once(':')?;
    name.trim()
        .eq_ignore_ascii_case(LENGTH_NAME)
        .then_some(value)
}

/// 出力の直後に続いた `Content-Length` の値。ほかの項目の行は読まない。
fn glued_value(line: &str) -> Option<&str> {
    let (name, _) = line.split_once(':')?;
    let name = name.trim();
    if is_field_name(name) && before_length_name(name).is_none() {
        return None;
    }
    let (head, value) = line.rsplit_once(':')?;
    // `XContent-Length` や `X-Content-Length` は別の項目である。
    let continues_name = |ch: char| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-';
    (!before_length_name(head)?.ends_with(continues_name)).then_some(value)
}

/// `text` が `Content-Length` という名前で終わる場合は、その前の部分。
fn before_length_name(text: &str) -> Option<&str> {
    let at = text.len().checked_sub(LENGTH_NAME.len())?;
    let (before, name) = text.split_at_checked(at)?;
    name.eq_ignore_ascii_case(LENGTH_NAME).then_some(before)
}

/// HTTPと同じ、ヘッダの項目名に使える文字だけか。
fn is_field_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn text(bodies: Vec<Vec<u8>>) -> Vec<String> {
        bodies
            .into_iter()
            .map(|body| String::from_utf8(body).unwrap())
            .collect()
    }

    #[test]
    fn a_frame_declares_the_length_of_the_body_in_bytes() {
        assert_eq!(
            encode_frame("\"日本\"".as_bytes()),
            "Content-Length: 8\r\n\r\n\"日本\"".as_bytes()
        );
    }

    #[test]
    fn bodies_split_at_any_byte_are_reassembled_including_multibyte_characters() {
        let stream: Vec<u8> = ["\"日本語😀\"", "{}"]
            .iter()
            .flat_map(|body| encode_frame(body.as_bytes()))
            .collect();

        for size in [1, 2, 7, stream.len()] {
            let mut decoder = FrameDecoder::default();
            let bodies: Vec<Vec<u8>> = stream
                .chunks(size)
                .flat_map(|chunk| decoder.push(chunk))
                .collect();
            assert_eq!(text(bodies), ["\"日本語😀\"", "{}"], "chunk size {size}");
        }
    }

    #[test]
    fn header_names_ignore_case_and_other_headers_are_skipped() {
        let mut decoder = FrameDecoder::default();

        let bodies = decoder.push(
            b"content-type: application/vscode-jsonrpc; charset=utf-8\r\n\
              X-Content-Length: 99\r\nCONTENT-LENGTH:2\r\n\r\n{}",
        );

        assert_eq!(text(bodies), ["{}"]);
    }

    #[test]
    fn a_length_written_inside_another_header_is_not_read() {
        for header in [
            "Content-Length: 2\r\nX-Note: Content-Length: 100",
            "X-Note: Content-Length: 100\r\nContent-Length: 2",
            "Content-Length: 2\r\nXContent-Length: 100",
            "XContent-Length: 100\r\nContent-Length: 2",
            "Content-Length: 2\r\nX_Content-Length: 100",
        ] {
            let mut decoder = FrameDecoder::default();

            let bodies = decoder.push(format!("{header}\r\n\r\n{{}}").as_bytes());

            assert_eq!(text(bodies), ["{}"], "{header:?}");
        }
    }

    #[test]
    fn broken_headers_and_stray_output_do_not_lose_the_following_messages() {
        for garbage in [
            "Content-Length: abc\r\n\r\n",
            "Content-Length: -5\r\n\r\n",
            "Content-Length: 99999999999\r\n\r\n",
            "Content-Type: text\r\n\r\n",
            "starting server\n",
            "INFO: starting server\n",
            "Content-Type: text\r\n\r\n{\"stray\":1}",
        ] {
            let mut decoder = FrameDecoder::default();
            let mut stream = garbage.as_bytes().to_vec();
            stream.extend(encode_frame(b"{}"));

            assert_eq!(text(decoder.push(&stream)), ["{}"], "{garbage:?}");
        }
    }

    #[test]
    fn output_without_any_header_is_dropped_before_the_next_message() {
        let mut decoder = FrameDecoder::default();

        let mut line = [b'x'; 1024];
        line[1023] = b'\n';
        for _ in 0..100 {
            assert!(decoder.push(&line).is_empty());
        }

        assert_eq!(text(decoder.push(&encode_frame(b"{}"))), ["{}"]);
    }

    #[test]
    fn a_header_glued_to_a_word_loses_only_that_message() {
        let mut stream = b"xxx".to_vec();
        stream.extend(encode_frame(br#"{"a":1}"#));
        stream.extend(encode_frame(b"{}"));

        assert_eq!(text(FrameDecoder::default().push(&stream)), ["{}"]);
    }

    #[test]
    fn messages_of_every_kind_survive_a_round_trip() {
        let messages = [
            JsonRpcMessage::Request {
                id: JsonRpcId::Number(1),
                method: "initialize".to_string(),
                params: Some(json!({"rootUri": "file:///repo"})),
            },
            JsonRpcMessage::Request {
                id: JsonRpcId::String("a".to_string()),
                method: "shutdown".to_string(),
                params: None,
            },
            JsonRpcMessage::Response {
                id: Some(JsonRpcId::Number(1)),
                result: Ok(Value::Null),
            },
            JsonRpcMessage::Response {
                id: None,
                result: Err(JsonRpcError {
                    code: JsonRpcError::METHOD_NOT_FOUND,
                    message: "nope".to_string(),
                    data: Some(json!([1])),
                }),
            },
            JsonRpcMessage::Notification {
                method: "exit".to_string(),
                params: None,
            },
        ];

        let stream: Vec<u8> = messages.iter().flat_map(JsonRpcMessage::encode).collect();
        let parsed: Vec<JsonRpcMessage> = FrameDecoder::default()
            .push(&stream)
            .iter()
            .map(|body| JsonRpcMessage::parse(body).unwrap())
            .collect();

        assert_eq!(parsed, messages);
    }

    #[test]
    fn bodies_that_are_not_messages_are_rejected() {
        for body in [
            "",
            "[]",
            r#"{"jsonrpc":"2.0"}"#,
            r#"{"jsonrpc":"2.0","id":1.5,"method":"a"}"#,
            r#"{"jsonrpc":"2.0","method":1}"#,
            r#"{"id":1,"result":null}"#,
            r#"{"jsonrpc":"1.0","id":1,"result":null}"#,
            r#"{"jsonrpc":2.0,"method":"a"}"#,
            r#"{"jsonrpc":"2.0","result":null}"#,
            r#"{"jsonrpc":"2.0","id":1}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":1,"error":{"code":1,"message":"a"}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":1,"error":null}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":null}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":{"message":"a"}}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":1}}"#,
        ] {
            assert!(JsonRpcMessage::parse(body.as_bytes()).is_err(), "{body}");
        }
    }
}
