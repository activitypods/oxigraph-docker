mod backup;
mod config;
mod datasets;
mod functions;
mod http;
mod jsonld;
mod sparql;

use crate::backup::Tasks;
use crate::config::Config;
use crate::datasets::Datasets;
use oxhttp::Server;
use std::env;
use std::error::Error;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::process;
use std::sync::Arc;
use std::thread;
use std::thread::available_parallelism;
use std::time::Duration;

// glibc keeps the memory of closed stores, jemalloc gives it back
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

pub struct App {
    config: Config,
    datasets: Datasets,
    tasks: Tasks,
}

fn main() -> Result<(), Box<dyn Error>> {
    if env::args().nth(1).as_deref() == Some("healthcheck") {
        process::exit(i32::from(!healthcheck()));
    }
    let config = Config::from_env()?;
    let datasets = Datasets::new(&config)?;
    let app = Arc::new(App {
        tasks: Tasks::default(),
        datasets,
        config,
    });

    let maintenance = Arc::clone(&app);
    thread::Builder::new()
        .name("maintenance".into())
        .spawn(move || {
            loop {
                thread::sleep(Duration::from_secs(10));
                maintenance.datasets.maintenance();
            }
        })?;

    let handler = Arc::clone(&app);
    let mut server = Server::new(move |request| http::handle(&handler, request))
        .with_global_timeout(Duration::from_secs(app.config.http_timeout))
        .with_server_name(concat!("oxigraph-docker/", env!("CARGO_PKG_VERSION")))?
        .with_max_concurrent_connections(available_parallelism()?.get() * 128);
    for socket in app.config.bind.to_socket_addrs()? {
        server = server.bind(socket);
    }
    let server = server.spawn()?;
    eprintln!(
        "Listening on http://{} (data in {})",
        app.config.bind,
        app.config.base.display()
    );
    server.join()?;
    Ok(())
}

/// For Docker healthchecks, since the image has no shell nor curl
fn healthcheck() -> bool {
    let bind = env::var("BIND").unwrap_or_else(|_| "0.0.0.0:3030".into());
    let port = bind.rsplit(':').next().unwrap_or("3030");
    let Ok(mut stream) = TcpStream::connect(format!("127.0.0.1:{port}")) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    if stream
        .write_all(b"GET /$/ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut response = [0; 12];
    stream.read_exact(&mut response).is_ok() && response.ends_with(b" 200")
}
