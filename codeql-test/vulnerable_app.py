"""Deliberately vulnerable code: a probe of what CodeQL flags. Never merge, import or run it."""

import hashlib
import pickle
import sqlite3
import subprocess

import requests
from flask import Flask, make_response, redirect, request

app = Flask(__name__)


@app.route("/ping")
def ping():
    # py/command-line-injection
    host = request.args.get("host", "")
    return subprocess.check_output("ping -c 1 " + host, shell=True)


@app.route("/user")
def user():
    # py/sql-injection
    name = request.args.get("name", "")
    rows = sqlite3.connect("users.db").execute("SELECT * FROM users WHERE name = '" + name + "'")
    return str(rows.fetchall())


@app.route("/file")
def read_file():
    # py/path-injection
    with open("/var/data/" + request.args.get("path", "")) as handle:
        return handle.read()


@app.route("/load", methods=["POST"])
def load():
    # py/unsafe-deserialization
    return str(pickle.loads(request.data))


@app.route("/calc")
def calc():
    # py/code-injection
    return str(eval(request.args.get("expr", "")))


@app.route("/hello")
def hello():
    # py/reflective-xss
    return make_response("<h1>Hello " + request.args.get("name", "") + "</h1>")


@app.route("/go")
def go():
    # py/url-redirection
    return redirect(request.args.get("next", ""))


@app.route("/fetch")
def fetch():
    # py/full-ssrf, py/request-without-cert-validation
    return requests.get(request.args.get("url", ""), verify=False).text


@app.route("/register", methods=["POST"])
def register():
    # py/weak-sensitive-data-hashing
    password = request.form["password"]
    return hashlib.md5(password.encode()).hexdigest()


@app.route("/boom")
def boom():
    # py/stack-trace-exposure
    try:
        return str(1 / int(request.args.get("n", "0")))
    except Exception as error:
        import traceback

        return traceback.format_exc() + str(error)


if __name__ == "__main__":
    # py/flask-debug
    app.run(debug=True)
