//! WS-Man (`[MS-WSMV]`) SOAP 1.2 XML request builders and `quick-xml` response parsers.

use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use quick_xml::events::Event;
use quick_xml::Reader;
use uuid::Uuid;

pub const SOAP_CONTENT_TYPE: &str = "application/soap+xml;charset=UTF-8";

const ACTION_CREATE: &str = "http://schemas.xmlsoap.org/ws/2004/09/transfer/Create";
const ACTION_COMMAND: &str = "http://schemas.microsoft.com/wbem/wsman/1/windows/shell/Command";
const ACTION_RECEIVE: &str = "http://schemas.microsoft.com/wbem/wsman/1/windows/shell/Receive";
const ACTION_SIGNAL: &str = "http://schemas.microsoft.com/wbem/wsman/1/windows/shell/Signal";
const ACTION_DELETE: &str = "http://schemas.xmlsoap.org/ws/2004/09/transfer/Delete";
pub const SIGNAL_TERMINATE: &str =
    "http://schemas.microsoft.com/wbem/wsman/1/windows/shell/signal/terminate";
const RESOURCE_CMD_SHELL: &str = "http://schemas.microsoft.com/wbem/wsman/1/windows/shell/cmd";
const STATE_DONE_SUFFIX: &str = "/CommandState/Done";

/// Escape XML text content / attribute values.
pub fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn new_message_id() -> String {
    format!("uuid:{}", Uuid::new_v4())
}

/// Build WS-Man `CreateShell` SOAP envelope.
pub fn build_create_shell_xml(endpoint_url: &str, op_timeout_secs: u64) -> String {
    let msg_id = new_message_id();
    let url = xml_escape(endpoint_url);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"
            xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing"
            xmlns:w="http://schemas.dmtf.org/wbem/wsman/1/wsman.xsd"
            xmlns:p="http://schemas.microsoft.com/wbem/wsman/1/wsman.xsd"
            xmlns:rsp="http://schemas.microsoft.com/wbem/wsman/1/windows/shell">
  <s:Header>
    <a:To>{url}</a:To>
    <w:ResourceURI s:mustUnderstand="true">{RESOURCE_CMD_SHELL}</w:ResourceURI>
    <a:ReplyTo>
      <a:Address s:mustUnderstand="true">http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</a:Address>
    </a:ReplyTo>
    <a:Action s:mustUnderstand="true">{ACTION_CREATE}</a:Action>
    <w:MaxEnvelopeSize s:mustUnderstand="true">512000</w:MaxEnvelopeSize>
    <a:MessageID>{msg_id}</a:MessageID>
    <w:Locale xml:lang="en-US" s:mustUnderstand="false"/>
    <p:DataLocale xml:lang="en-US" s:mustUnderstand="false"/>
    <w:OperationTimeout>PT{op_timeout_secs}S</w:OperationTimeout>
    <w:OptionSet>
      <w:Option Name="WINRS_NOPROFILE">TRUE</w:Option>
      <w:Option Name="WINRS_CODEPAGE">65001</w:Option>
    </w:OptionSet>
  </s:Header>
  <s:Body>
    <rsp:Shell>
      <rsp:InputStreams>stdin</rsp:InputStreams>
      <rsp:OutputStreams>stdout stderr</rsp:OutputStreams>
    </rsp:Shell>
  </s:Body>
</s:Envelope>"#
    )
}

/// Build WS-Man `ExecuteCommand` SOAP envelope.
pub fn build_command_xml(
    endpoint_url: &str,
    shell_id: &str,
    command: &str,
    arguments: &[&str],
    skip_cmd_shell: bool,
    op_timeout_secs: u64,
) -> String {
    let msg_id = new_message_id();
    let url = xml_escape(endpoint_url);
    let sid = xml_escape(shell_id);
    let cmd = xml_escape(command);
    let skip_val = if skip_cmd_shell { "TRUE" } else { "FALSE" };
    let mut args_xml = String::new();
    for arg in arguments {
        args_xml.push_str("<rsp:Arguments>");
        args_xml.push_str(&xml_escape(arg));
        args_xml.push_str("</rsp:Arguments>");
    }

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"
            xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing"
            xmlns:w="http://schemas.dmtf.org/wbem/wsman/1/wsman.xsd"
            xmlns:p="http://schemas.microsoft.com/wbem/wsman/1/wsman.xsd"
            xmlns:rsp="http://schemas.microsoft.com/wbem/wsman/1/windows/shell">
  <s:Header>
    <a:To>{url}</a:To>
    <w:ResourceURI s:mustUnderstand="true">{RESOURCE_CMD_SHELL}</w:ResourceURI>
    <a:ReplyTo>
      <a:Address s:mustUnderstand="true">http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</a:Address>
    </a:ReplyTo>
    <a:Action s:mustUnderstand="true">{ACTION_COMMAND}</a:Action>
    <w:MaxEnvelopeSize s:mustUnderstand="true">512000</w:MaxEnvelopeSize>
    <a:MessageID>{msg_id}</a:MessageID>
    <w:Locale xml:lang="en-US" s:mustUnderstand="false"/>
    <p:DataLocale xml:lang="en-US" s:mustUnderstand="false"/>
    <w:OperationTimeout>PT{op_timeout_secs}S</w:OperationTimeout>
    <w:SelectorSet>
      <w:Selector Name="ShellId">{sid}</w:Selector>
    </w:SelectorSet>
    <w:OptionSet>
      <w:Option Name="WINRS_CONSOLEMODE_STDIN">TRUE</w:Option>
      <w:Option Name="WINRS_SKIP_CMD_SHELL">{skip_val}</w:Option>
    </w:OptionSet>
  </s:Header>
  <s:Body>
    <rsp:CommandLine>
      <rsp:Command>{cmd}</rsp:Command>{args_xml}
    </rsp:CommandLine>
  </s:Body>
</s:Envelope>"#
    )
}

/// Build WS-Man `Receive` SOAP envelope to pull stdout/stderr chunks & exit status.
pub fn build_receive_xml(
    endpoint_url: &str,
    shell_id: &str,
    command_id: &str,
    op_timeout_secs: u64,
) -> String {
    let msg_id = new_message_id();
    let url = xml_escape(endpoint_url);
    let sid = xml_escape(shell_id);
    let cid = xml_escape(command_id);

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"
            xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing"
            xmlns:w="http://schemas.dmtf.org/wbem/wsman/1/wsman.xsd"
            xmlns:p="http://schemas.microsoft.com/wbem/wsman/1/wsman.xsd"
            xmlns:rsp="http://schemas.microsoft.com/wbem/wsman/1/windows/shell">
  <s:Header>
    <a:To>{url}</a:To>
    <w:ResourceURI s:mustUnderstand="true">{RESOURCE_CMD_SHELL}</w:ResourceURI>
    <a:ReplyTo>
      <a:Address s:mustUnderstand="true">http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</a:Address>
    </a:ReplyTo>
    <a:Action s:mustUnderstand="true">{ACTION_RECEIVE}</a:Action>
    <w:MaxEnvelopeSize s:mustUnderstand="true">512000</w:MaxEnvelopeSize>
    <a:MessageID>{msg_id}</a:MessageID>
    <w:Locale xml:lang="en-US" s:mustUnderstand="false"/>
    <p:DataLocale xml:lang="en-US" s:mustUnderstand="false"/>
    <w:OperationTimeout>PT{op_timeout_secs}S</w:OperationTimeout>
    <w:SelectorSet>
      <w:Selector Name="ShellId">{sid}</w:Selector>
    </w:SelectorSet>
  </s:Header>
  <s:Body>
    <rsp:Receive>
      <rsp:DesiredStream CommandId="{cid}">stdout stderr</rsp:DesiredStream>
    </rsp:Receive>
  </s:Body>
</s:Envelope>"#
    )
}

/// Build WS-Man `Signal` SOAP envelope (e.g. terminate running command on timeout).
pub fn build_signal_xml(
    endpoint_url: &str,
    shell_id: &str,
    command_id: &str,
    signal_code: &str,
) -> String {
    let msg_id = new_message_id();
    let url = xml_escape(endpoint_url);
    let sid = xml_escape(shell_id);
    let cid = xml_escape(command_id);
    let code = xml_escape(signal_code);

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"
            xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing"
            xmlns:w="http://schemas.dmtf.org/wbem/wsman/1/wsman.xsd"
            xmlns:p="http://schemas.microsoft.com/wbem/wsman/1/wsman.xsd"
            xmlns:rsp="http://schemas.microsoft.com/wbem/wsman/1/windows/shell">
  <s:Header>
    <a:To>{url}</a:To>
    <w:ResourceURI s:mustUnderstand="true">{RESOURCE_CMD_SHELL}</w:ResourceURI>
    <a:ReplyTo>
      <a:Address s:mustUnderstand="true">http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</a:Address>
    </a:ReplyTo>
    <a:Action s:mustUnderstand="true">{ACTION_SIGNAL}</a:Action>
    <w:MaxEnvelopeSize s:mustUnderstand="true">512000</w:MaxEnvelopeSize>
    <a:MessageID>{msg_id}</a:MessageID>
    <w:OperationTimeout>PT10S</w:OperationTimeout>
    <w:SelectorSet>
      <w:Selector Name="ShellId">{sid}</w:Selector>
    </w:SelectorSet>
  </s:Header>
  <s:Body>
    <rsp:Signal CommandId="{cid}">
      <rsp:Code>{code}</rsp:Code>
    </rsp:Signal>
  </s:Body>
</s:Envelope>"#
    )
}

/// Build WS-Man `DeleteShell` SOAP envelope.
pub fn build_delete_shell_xml(endpoint_url: &str, shell_id: &str) -> String {
    let msg_id = new_message_id();
    let url = xml_escape(endpoint_url);
    let sid = xml_escape(shell_id);

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"
            xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing"
            xmlns:w="http://schemas.dmtf.org/wbem/wsman/1/wsman.xsd"
            xmlns:p="http://schemas.microsoft.com/wbem/wsman/1/wsman.xsd">
  <s:Header>
    <a:To>{url}</a:To>
    <w:ResourceURI s:mustUnderstand="true">{RESOURCE_CMD_SHELL}</w:ResourceURI>
    <a:ReplyTo>
      <a:Address s:mustUnderstand="true">http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</a:Address>
    </a:ReplyTo>
    <a:Action s:mustUnderstand="true">{ACTION_DELETE}</a:Action>
    <w:MaxEnvelopeSize s:mustUnderstand="true">512000</w:MaxEnvelopeSize>
    <a:MessageID>{msg_id}</a:MessageID>
    <w:OperationTimeout>PT10S</w:OperationTimeout>
    <w:SelectorSet>
      <w:Selector Name="ShellId">{sid}</w:Selector>
    </w:SelectorSet>
  </s:Header>
  <s:Body/>
</s:Envelope>"#
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoapFault {
    pub code: Option<String>,
    pub subcode: Option<String>,
    pub reason: String,
    pub wsman_code: Option<String>,
    pub is_operation_timeout: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceiveOutcome {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub done: bool,
    pub exit_code: Option<i32>,
}

fn local_name(raw: &[u8]) -> &[u8] {
    match raw.iter().rposition(|&b| b == b':') {
        Some(pos) => &raw[pos + 1..],
        None => raw,
    }
}

/// Detect and parse a SOAP Fault envelope (including WS-Man `TimedOut` detection).
pub fn parse_soap_fault(xml: &str) -> Option<SoapFault> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut in_fault = false;
    let mut path: Vec<String> = Vec::new();
    let mut code: Option<String> = None;
    let mut subcode: Option<String> = None;
    let mut reasons: Vec<String> = Vec::new();
    let mut wsman_code: Option<String> = None;
    let mut detail_msg: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let lname = String::from_utf8_lossy(local_name(e.name().as_ref())).into_owned();
                if lname == "Fault" {
                    in_fault = true;
                }
                if in_fault && lname == "WSManFault" {
                    for attr in e.attributes().flatten() {
                        if local_name(attr.key.as_ref()) == b"Code" {
                            if let Ok(v) = attr.unescape_value() {
                                wsman_code = Some(v.into_owned());
                            }
                        }
                    }
                }
                path.push(lname);
            }
            Ok(Event::Empty(e)) => {
                let lname = String::from_utf8_lossy(local_name(e.name().as_ref())).into_owned();
                if in_fault && lname == "WSManFault" {
                    for attr in e.attributes().flatten() {
                        if local_name(attr.key.as_ref()) == b"Code" {
                            if let Ok(v) = attr.unescape_value() {
                                wsman_code = Some(v.into_owned());
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(t)) if in_fault => {
                let text = t.unescape().map(|c| c.into_owned()).unwrap_or_default();
                if text.is_empty() {
                    continue;
                }
                let cur = path.last().map(String::as_str).unwrap_or("");
                let parent = path
                    .len()
                    .checked_sub(2)
                    .and_then(|i| path.get(i))
                    .map(String::as_str)
                    .unwrap_or("");
                match (parent, cur) {
                    ("Code", "Value") => code = Some(text),
                    ("Subcode", "Value") => subcode = Some(text),
                    ("Reason", "Text") => reasons.push(text),
                    (_, "Message") => detail_msg = Some(text),
                    _ => {}
                }
            }
            Ok(Event::End(_)) => {
                let popped = path.pop();
                if popped.as_deref() == Some("Fault") {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    if !in_fault {
        return None;
    }

    let is_timeout = wsman_code.as_deref() == Some("2150858793")
        || subcode
            .as_deref()
            .is_some_and(|s| s.ends_with("TimedOut") || s.contains("TimedOut"));

    let reason = if let Some(msg) = detail_msg.filter(|s| !s.is_empty()) {
        msg
    } else if !reasons.is_empty() {
        reasons.join("; ")
    } else if let Some(sc) = &subcode {
        format!("SOAP fault: {sc}")
    } else {
        "WinRM SOAP fault".to_string()
    };

    Some(SoapFault {
        code,
        subcode,
        reason,
        wsman_code,
        is_operation_timeout: is_timeout,
    })
}

/// Extract `ShellId` from a WS-Man `CreateShell` response.
pub fn parse_create_shell_response(xml: &str) -> Result<String> {
    if let Some(fault) = parse_soap_fault(xml) {
        anyhow::bail!("WinRM CreateShell fault: {}", fault.reason);
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut capture = false;
    let mut shell_id = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if lname == b"ShellId" {
                    capture = true;
                } else if lname == b"Selector" {
                    for attr in e.attributes().flatten() {
                        if local_name(attr.key.as_ref()) == b"Name" {
                            if let Ok(v) = attr.unescape_value() {
                                if v == "ShellId" {
                                    capture = true;
                                }
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(t)) if capture => {
                let val = t.unescape().context("unescape ShellId")?.trim().to_string();
                if !val.is_empty() {
                    shell_id = Some(val);
                    break;
                }
            }
            Ok(Event::End(_)) => {
                capture = false;
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(anyhow!("parse CreateShell XML failed: {e}")),
            _ => {}
        }
    }

    shell_id.ok_or_else(|| anyhow!("WinRM CreateShell response missing ShellId"))
}

/// Extract `CommandId` from a WS-Man `Command` response.
pub fn parse_command_response(xml: &str) -> Result<String> {
    if let Some(fault) = parse_soap_fault(xml) {
        anyhow::bail!("WinRM ExecuteCommand fault: {}", fault.reason);
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut in_command_id = false;
    let mut command_id = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                if local_name(e.name().as_ref()) == b"CommandId" {
                    in_command_id = true;
                }
            }
            Ok(Event::Text(t)) if in_command_id => {
                let val = t
                    .unescape()
                    .context("unescape CommandId")?
                    .trim()
                    .to_string();
                if !val.is_empty() {
                    command_id = Some(val);
                    break;
                }
            }
            Ok(Event::End(_)) => {
                in_command_id = false;
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(anyhow!("parse CommandResponse XML failed: {e}")),
            _ => {}
        }
    }

    command_id.ok_or_else(|| anyhow!("WinRM CommandResponse missing CommandId"))
}

/// Parse a WS-Man `ReceiveResponse` extracting decoded stdout/stderr chunks, `CommandState`, and `ExitCode`.
pub fn parse_receive_response(xml: &str) -> Result<ReceiveOutcome> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut out = ReceiveOutcome::default();
    let mut active_stream: Option<String> = None;
    let mut in_exit_code = false;
    let mut stream_b64_buf = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if lname == b"Stream" {
                    stream_b64_buf.clear();
                    for attr in e.attributes().flatten() {
                        if local_name(attr.key.as_ref()) == b"Name" {
                            if let Ok(v) = attr.unescape_value() {
                                active_stream = Some(v.into_owned());
                            }
                        }
                    }
                } else if lname == b"CommandState" {
                    for attr in e.attributes().flatten() {
                        if local_name(attr.key.as_ref()) == b"State" {
                            if let Ok(v) = attr.unescape_value() {
                                if v.ends_with(STATE_DONE_SUFFIX)
                                    || v.eq_ignore_ascii_case("Done")
                                {
                                    out.done = true;
                                }
                            }
                        }
                    }
                } else if lname == b"ExitCode" {
                    in_exit_code = true;
                }
            }
            Ok(Event::Empty(e)) => {
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if lname == b"CommandState" {
                    for attr in e.attributes().flatten() {
                        if local_name(attr.key.as_ref()) == b"State" {
                            if let Ok(v) = attr.unescape_value() {
                                if v.ends_with(STATE_DONE_SUFFIX)
                                    || v.eq_ignore_ascii_case("Done")
                                {
                                    out.done = true;
                                }
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(t)) => {
                if active_stream.is_some() {
                    if let Ok(s) = t.unescape() {
                        stream_b64_buf.push_str(s.trim());
                    }
                } else if in_exit_code {
                    if let Ok(s) = t.unescape() {
                        if let Ok(code) = s.trim().parse::<i32>() {
                            out.exit_code = Some(code);
                        }
                    }
                }
            }
            Ok(Event::End(e)) => {
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if lname == b"Stream" {
                    if let Some(name) = active_stream.take() {
                        if !stream_b64_buf.is_empty() {
                            let clean: String = stream_b64_buf
                                .chars()
                                .filter(|c| !c.is_whitespace())
                                .collect();
                            if !clean.is_empty() {
                                let decoded = base64::engine::general_purpose::STANDARD
                                    .decode(&clean)
                                    .with_context(|| {
                                        format!("decode base64 WinRM {name} stream chunk")
                                    })?;
                                if name.eq_ignore_ascii_case("stdout") {
                                    out.stdout.extend_from_slice(&decoded);
                                } else if name.eq_ignore_ascii_case("stderr") {
                                    out.stderr.extend_from_slice(&decoded);
                                }
                            }
                        }
                    }
                    stream_b64_buf.clear();
                } else if lname == b"ExitCode" {
                    in_exit_code = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(anyhow!("parse ReceiveResponse XML failed: {e}")),
            _ => {}
        }
    }

    Ok(out)
}
