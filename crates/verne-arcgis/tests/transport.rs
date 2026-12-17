use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;
use std::time::Duration;

use verne_arcgis::{Credentials, Fetch, HttpFetch};

const REFUSED: &str =
    "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
const ANSWERED: &str = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";

fn skip_request(stream: &TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().expect("a second handle"));
    let mut line = String::new();
    while reader.read_line(&mut line).expect("a header") > 2 {
        line.clear();
    }
}

fn serve(responses: Vec<&'static str>, delay: Duration) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let url = format!(
        "http://{}/0/query",
        listener.local_addr().expect("the address")
    );
    let server = std::thread::spawn(move || {
        for response in responses {
            let (mut stream, _) = listener.accept().expect("a connection");
            skip_request(&stream);
            std::thread::sleep(delay);
            stream.write_all(response.as_bytes()).expect("an answer");
        }
    });
    (url, server)
}

#[test]
fn a_read_is_sent_again_after_a_dropped_connection_and_a_503() {
    let dropped = "";
    let (url, server) = serve(vec![dropped, REFUSED, ANSWERED], Duration::ZERO);
    let fetch = HttpFetch::new(Credentials::Anonymous).expect("a client");
    assert_eq!(fetch.get(&url, &[]).expect("the third answer"), b"{}");
    server.join().expect("the server thread");
}

#[test]
#[ignore = "takes 31 seconds"]
fn a_request_slower_than_30_seconds_is_answered() {
    let (url, server) = serve(vec![ANSWERED], Duration::from_secs(31));
    let fetch = HttpFetch::new(Credentials::Anonymous).expect("a client");
    assert_eq!(fetch.get(&url, &[]).expect("the slow answer"), b"{}");
    server.join().expect("the server thread");
}
