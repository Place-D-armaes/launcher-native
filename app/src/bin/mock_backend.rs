use async_std::{
    io::{BufReadExt, ReadExt, WriteExt},
    net::{TcpListener, TcpStream},
    task,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const ACCESS: &str = "mock-access-token";
const REFRESH: &str = "mock-refresh-token";
const UUID: &str = "550e8400-e29b-41d4-a716-446655440000";
const BUILD_BYTES: &[u8] = b"mock build file\n";

#[async_std::main]
async fn main() -> std::io::Result<()> {
    let address =
        std::env::var("PLACEDARMES_MOCK_ADDR").unwrap_or_else(|_| "127.0.0.1:8765".to_owned());
    let listener = TcpListener::bind(&address).await?;
    let address = listener.local_addr()?.to_string();
    println!("Mock API listening at http://{address}");
    while let Ok((stream, _)) = listener.accept().await {
        let client_address = address.clone();
        task::spawn(async move {
            let _ = handle(stream, &client_address).await;
        });
    }
    Ok(())
}

async fn handle(mut stream: TcpStream, address: &str) -> std::io::Result<()> {
    let mut reader = async_std::io::BufReader::new(&mut stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).await?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts
        .next()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default();
    let mut content_length = 0;
    let mut bearer = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
            if name.eq_ignore_ascii_case("authorization") {
                bearer = value.trim().to_owned();
            }
        }
    }
    let mut body = vec![0; content_length.min(1024 * 1024)];
    reader.read_exact(&mut body).await?;
    drop(reader);
    let input: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);

    let (status, content_type, response) = match (method, path) {
        ("POST", "/api/login") if input["username"] == "2fa" => (200, "application/json", json!({"status":"2FA_REQUIRED","userId":12,"message":"Код 123456 отправлен в Telegram"}).to_string().into_bytes()),
        ("POST", "/api/login") => login_response(),
        ("POST", "/api/login/2fa-verify") if input["code"] == "123456" => login_response(),
        ("POST", "/api/login/2fa-verify") => (401, "application/json", json!({"message":"Неверный код"}).to_string().into_bytes()),
        ("POST", "/api/refresh") if input["refreshToken"] == REFRESH => (200, "application/json", json!({"accessToken":ACCESS,"refreshToken":REFRESH}).to_string().into_bytes()),
        ("POST", "/api/refresh") => (401, "application/json", b"{}".to_vec()),
        ("POST", "/api/logout") => (204, "application/json", Vec::new()),
        ("GET", "/api/me") if bearer == format!("Bearer {ACCESS}") => (200, "application/json", user_response()),
        ("GET", "/api/me") => (401, "application/json", b"{}".to_vec()),
        ("GET", "/api/launcher/config") => (200, "application/json", json!({
            "projectName":"Place D'armes (mock)","apiBaseUrl":format!("http://{address}"),"latestLauncherVersion":"0.1.0","minSupportedVersion":"0.1.0",
            "downloadUrls":{"windows":"","macLinux":""},"ramLimits":{"minMb":2048,"maxMb":16384,"defaultMb":4096,"stepMb":512},
            "links":{"site":"https://example.com","register":"https://example.com/register","discord":"https://discord.gg/placedarmes","telegram":"https://t.me/place_darmes"}
        }).to_string().into_bytes()),
        ("GET", "/api/launcher/servers") => (200, "application/json", servers().to_string().into_bytes()),
        ("GET", "/api/launcher/servers/server1") => (200, "application/json", server().to_string().into_bytes()),
        ("GET", "/api/launcher/servers/server1/status") => (200, "application/json", json!({"status":"ONLINE","onlinePlayers":3,"maxPlayers":100,"pingMs":8}).to_string().into_bytes()),
        ("GET", "/api/launcher/news") => (200, "application/json", json!({"news":[{"title":"Тестовое объявление","description":"Новости приходят из mock API.","mediaUrl":"https://example.com"}]}).to_string().into_bytes()),
        ("GET", "/api/launcher/events") => (200, "application/json", json!({"events":[{"title":"Тестовый вайп","description":"В пятницу"}]}).to_string().into_bytes()),
        ("GET", "/api/launcher/modpacks/server1/manifest") => (200, "application/json", manifest(address).to_string().into_bytes()),
        ("GET", "/files/mock-build.txt") => (200, "text/plain", BUILD_BYTES.to_vec()),
        ("GET", "/api/skins/PlayerNick.png") => {
            (200, "image/png", mock_texture([72, 152, 220, 255]))
        }
        ("GET", "/api/capes/PlayerNick.png") => {
            (200, "image/png", mock_texture([180, 52, 72, 255]))
        }
        ("POST", "/api/launcher/game-session") if bearer == format!("Bearer {ACCESS}") => (200, "application/json", json!({"sessionTicket":"mock-session-ticket","username":"PlayerNick","uuid":UUID,"serverAddress":"127.0.0.1:25565","skinUrl":format!("http://{address}/api/skins/PlayerNick.png"),"capeUrl":format!("http://{address}/api/capes/PlayerNick.png"),"expiresIn":120}).to_string().into_bytes()),
        ("POST", "/api/launcher/game-session") => (401, "application/json", b"{}".to_vec()),
        _ => (404, "application/json", json!({"message":"mock route not found"}).to_string().into_bytes()),
    };
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        401 => "Unauthorized",
        _ => "Not Found",
    };
    let head = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", response.len());
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&response).await?;
    stream.flush().await
}

fn login_response() -> (u16, &'static str, Vec<u8>) {
    (
        200,
        "application/json",
        json!({"status":"Успех","accessToken":ACCESS,"refreshToken":REFRESH})
            .to_string()
            .into_bytes(),
    )
}
fn user_response() -> Vec<u8> {
    json!({"authenticated":true,"user":{"id":12,"username":"PlayerNick","uuid":UUID,"role":"PLAYER","donateTier":"VIP","avatar":null,"isBanned":false,"banReason":null}}).to_string().into_bytes()
}
fn server() -> Value {
    json!({"id":"server1","name":"Mock Server","shortDescription":"Демо-сервер","description":"Локальный mock сервер.","mcVersion":"1.7.10","loader":"Forge","loaderVersion":"10.13.4.1614","address":"127.0.0.1","port":25565,"modpackId":"server1","recommendedRamMb":4096,"minRamMb":2048,"javaVersion":"8","status":"ONLINE","onlinePlayers":3,"maxPlayers":100,"pingMs":8})
}
fn servers() -> Value {
    json!({"servers":[server()]})
}
fn mock_texture(color: [u8; 4]) -> Vec<u8> {
    let image = image::RgbaImage::from_fn(64, 64, |x, y| {
        if (x / 8 + y / 8) % 2 == 0 {
            image::Rgba(color)
        } else {
            image::Rgba([
                color[0].saturating_sub(24),
                color[1].saturating_sub(24),
                color[2].saturating_sub(24),
                color[3],
            ])
        }
    });
    let mut output = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut output, image::ImageFormat::Png)
        .expect("encoding an in-memory PNG succeeds");
    output.into_inner()
}
fn manifest(address: &str) -> Value {
    let hash = format!("{:x}", Sha256::digest(BUILD_BYTES));
    json!({"modpackId":"server1","mcVersion":"1.7.10","loader":"Forge","loaderVersion":"10.13.4.1614","java":{"requiredVersion":"8","downloadUrl":"https://adoptium.net/temurin/releases/?version=8"},"cleanupRules":[{"folder":"mods","strict":true},{"folder":"coremods","strict":true},{"folder":"scripts","strict":true}],"totalFiles":1,"totalSizeBytes":BUILD_BYTES.len(),"files":[{"path":"mods/mock-build.txt","size":BUILD_BYTES.len(),"sha256":hash,"downloadUrl":format!("http://{address}/files/mock-build.txt")}],"generatedAt":"2026-01-01T00:00:00Z","signature":"unverified-mock"})
}
