//! 账号并发回归的共享 HTTP 状态服务与确定性同步原语。
//!
//! @author kongweiguang

use std::{
    io::Write,
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use super::{MobileAccountManager, StoredMobileAccount, device_sync::tests::read_http_request};

#[derive(Debug)]
pub(super) struct MockServerState {
    pub(super) requests: Vec<String>,
    pub(super) registered: bool,
    pub(super) token_valid: bool,
}

/// 启动有真实注册/令牌状态的 HTTP 服务；可选闸门用于精确暂停注册或 DELETE 响应。
pub(super) fn spawn_stateful_server(
    expected_requests: usize,
    delete_status: u16,
    delete_delay: Duration,
    register_started: Option<Sender<()>>,
    release_register: Option<Receiver<()>>,
) -> (
    String,
    Arc<Mutex<MockServerState>>,
    Arc<AtomicBool>,
    JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let addr = listener.local_addr().expect("mock server addr");
    let state = Arc::new(Mutex::new(MockServerState {
        requests: Vec::new(),
        registered: true,
        token_valid: true,
    }));
    let server_state = Arc::clone(&state);
    let stop = Arc::new(AtomicBool::new(false));
    let server_stop = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        let mut handled = 0usize;
        let deadline = Instant::now() + Duration::from_secs(20);
        while handled < expected_requests
            && !server_stop.load(Ordering::SeqCst)
            && Instant::now() < deadline
        {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    // Windows Winsock2 下接受的套接字会继承监听器的非阻塞标志，必须显式切回阻塞态。
                    socket
                        .set_nonblocking(false)
                        .expect("set accepted socket blocking");
                    let request = read_http_request(&mut socket);
                    if request.trim().is_empty() {
                        continue;
                    }
                    let first_line = request.lines().next().unwrap_or("").to_string();
                    server_state.lock().unwrap().requests.push(request);
                    handled += 1;
                    let (status, body) = if first_line.starts_with("POST /api/v1/devices/register")
                    {
                        if let Some(started) = &register_started {
                            let _ = started.send(());
                        }
                        if let Some(release) = &release_register {
                            let _ = release.recv_timeout(Duration::from_secs(5));
                        }
                        server_state.lock().unwrap().registered = true;
                        (200, "{}".to_string())
                    } else if first_line.starts_with("GET /api/v1/devices") {
                        (200, r#"{"devices":[]}"#.to_string())
                    } else if first_line.starts_with("DELETE /api/v1/devices/") {
                        if !delete_delay.is_zero() {
                            std::thread::sleep(delete_delay);
                        }
                        let success = (200..300).contains(&delete_status) || delete_status == 404;
                        if success {
                            server_state.lock().unwrap().registered = false;
                        }
                        (
                            delete_status,
                            if success {
                                "{}".to_string()
                            } else {
                                r#"{"error":{"code":"internal","message":"injected DELETE failure"}}"#
                                    .to_string()
                            },
                        )
                    } else if first_line.starts_with("POST /api/v1/auth/logout") {
                        server_state.lock().unwrap().token_valid = false;
                        (200, "{}".to_string())
                    } else {
                        (
                            500,
                            r#"{"error":{"code":"internal","message":"unexpected request"}}"#
                                .to_string(),
                        )
                    };
                    let reason = match status {
                        200 => "OK",
                        400 => "Bad Request",
                        401 => "Unauthorized",
                        403 => "Forbidden",
                        404 => "Not Found",
                        422 => "Unprocessable Entity",
                        500 => "Internal Server Error",
                        _ => "Status",
                    };
                    let response = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes());
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://{addr}"), state, stop, handle)
}

/// 停止 Mock 服务并回收线程；未达到预期请求数时也不会让失败测试悬挂。
pub(super) fn stop_server(base_url: &str, stop: &AtomicBool, handle: JoinHandle<()>) {
    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(base_url.trim_start_matches("http://"));
    let _ = handle.join();
}

/// 按状态条件而非固定睡眠等待并发边界，避免回归测试依赖调度运气。
pub(super) fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for concurrent state"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 在会话提交锁内模拟账号 B 提交，确保旧操作恢复执行时同时看到新身份和新代次。
pub(super) async fn switch_session(manager: &MobileAccountManager, stored: StoredMobileAccount) {
    let _op = manager.session_op_lock.lock().await;
    let mut guard = manager.state.lock().unwrap();
    guard.session = Some(stored);
    manager.session_generation.fetch_add(1, Ordering::SeqCst);
}
