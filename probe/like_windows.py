"""Give a checkout on a Mac two habits of Windows, to run the tests under them:
a closed port refuses after 300 ms, not at once, and a port that is taken is
waited for. Never in the main checkout.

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
# A port that is taken is waited for there.
change("src/daemon.rs", "if cfg!(windows) { 3 } else { 0 }", "3", 1)
change("src/daemon.rs", "is_ok(), cfg!(windows));", "is_ok(), true);", 1)
