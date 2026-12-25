// Deliberately vulnerable code: a probe of what CodeQL flags. Never merge, import or run it.

const { exec } = require("child_process");
const crypto = require("crypto");
const fs = require("fs");
const path = require("path");
const express = require("express");
const mysql = require("mysql");

const app = express();
const db = mysql.createConnection({ host: "localhost", user: "root", database: "app" });

// js/command-line-injection, js/missing-rate-limiting
app.get("/ping", (req, res) => {
  exec("ping -c 1 " + req.query.host, (error, stdout) => res.send(stdout));
});

// js/sql-injection
app.get("/user", (req, res) => {
  db.query("SELECT * FROM users WHERE name = '" + req.query.name + "'", (error, rows) => res.json(rows));
});

// js/path-injection
app.get("/file", (req, res) => {
  res.send(fs.readFileSync(path.join("/var/data", req.query.path), "utf8"));
});

// js/code-injection
app.get("/calc", (req, res) => {
  res.send(String(eval(req.query.expr)));
});

// js/reflected-xss
app.get("/hello", (req, res) => {
  res.send("<h1>Hello " + req.query.name + "</h1>");
});

// js/server-side-unvalidated-url-redirection
app.get("/go", (req, res) => {
  res.redirect(req.query.next);
});

// js/request-forgery
app.get("/fetch", async (req, res) => {
  const response = await fetch(req.query.url);
  res.send(await response.text());
});

// js/regex-injection
app.get("/match", (req, res) => {
  res.send(String(new RegExp(req.query.pattern).test("some text to search")));
});

// js/insufficient-password-hash
app.post("/register", express.urlencoded({ extended: false }), (req, res) => {
  const password = req.body.password;
  res.send(crypto.createHash("md5").update(password).digest("hex"));
});

// js/insecure-randomness
app.get("/token", (req, res) => {
  const sessionToken = Math.random().toString(36).slice(2);
  res.cookie("session", sessionToken);
  res.send("ok");
});

// js/prototype-pollution-utility
function merge(target, source) {
  for (const key in source) {
    if (typeof source[key] === "object" && typeof target[key] === "object") {
      merge(target[key], source[key]);
    } else {
      target[key] = source[key];
    }
  }
  return target;
}

app.post("/settings", express.json(), (req, res) => {
  res.json(merge({}, req.body));
});

app.listen(3000);
