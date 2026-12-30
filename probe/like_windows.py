"""Give a checkout on a Mac two habits of Windows, to run the tests under them:
a closed port refuses after 300 ms, not at once, and a file that may not be
opened counts as held by another program. Never in the main checkout.

    python3 -I like_windows.py <checkout>    (git checkout src undoes it)"""
import pathlib, sys

root = pathlib.Path(sys.argv[1]).resolve()
assert root.name == "wt", root


def change(file, there, instead, times):
    path = root / file
    text = path.read_text()
    assert text.count(there) == times, (file, there, text.count(there))
    path.write_text(text.replace(there, instead))


late = ".inspect_err(|_| std::thread::sleep(CONNECT))"
client = (root / "src/api_client.rs").read_text()
change("src/api_client.rs", ".call()", ".call()" + late, client.count(".call()"))
change("src/api_client.rs", ".send_json(body)", ".send_json(body)" + late, client.count(".send_json(body)"))
change("src/api_client.rs", "connect_timeout(&port, CONNECT).is_err()", "connect_timeout(&port, CONNECT)" + late + ".is_err()", 1)
change("src/os/unix.rs", "pub fn is_held(_: &io::Error) -> bool {\n    false", "pub fn is_held(e: &io::Error) -> bool {\n    e.raw_os_error() == Some(13)", 1)
change("src/watcher.rs", "Path| match cfg!(unix) {", "Path| match cfg!(windows) {", 1)
change("src/watcher.rs", "        #[cfg(windows)]\n        assert!(while_held(&parent, read)", "        assert!(while_held(&parent, read)", 1)
