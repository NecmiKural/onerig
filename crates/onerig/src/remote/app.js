"use strict";

(function () {
  var statusLine = document.getElementById("status");
  var pairForm = document.getElementById("pair");
  var pairInput = document.getElementById("code");
  var sendForm = document.getElementById("send");
  var sendInput = document.getElementById("text");
  var messages = document.getElementById("messages");

  var boot = null;
  var after = 0;
  var paired = false;

  function setStatus(text) {
    statusLine.textContent = text;
  }

  function showPairing(show) {
    paired = !show;
    pairForm.hidden = !show;
    sendForm.hidden = show;
    if (show) {
      pairInput.focus();
    }
  }

  function addMessage(text) {
    var item = document.createElement("li");
    item.textContent = text;
    messages.appendChild(item);
  }

  function clearMessages() {
    messages.replaceChildren();
  }

  async function pair(code) {
    var response = await fetch("/pair", {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ code: code }),
    });
    if (response.ok) {
      showPairing(false);
      setStatus("paired");
    } else if (response.status === 403) {
      setStatus("wrong or expired code");
    } else {
      setStatus("pairing failed: " + response.status);
    }
  }

  async function send(text) {
    var response = await fetch("/send", {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ text: text }),
    });
    if (response.status === 401) {
      showPairing(true);
      setStatus("pair the page");
    } else if (!response.ok) {
      setStatus("send failed: " + response.status);
    }
  }

  async function poll() {
    try {
      var response = await fetch("/events?after=" + after, {
        credentials: "same-origin",
      });
      if (response.status === 401) {
        showPairing(true);
        setStatus("pair the page");
        return;
      }
      if (!response.ok) {
        setStatus("events failed: " + response.status);
        return;
      }
      var data = await response.json();
      if (boot !== data.boot) {
        boot = data.boot;
        after = 0;
        clearMessages();
        return;
      }
      data.messages.forEach(function (message) {
        addMessage(message.text);
        after = message.n;
      });
      showPairing(false);
      if (data.status) {
        setStatus(data.status);
      } else {
        setStatus("paired");
      }
    } catch (error) {
      setStatus("offline");
    }
  }

  async function run() {
    while (true) {
      await poll();
      await new Promise(function (resolve) {
        setTimeout(resolve, paired ? 100 : 2000);
      });
    }
  }

  pairForm.addEventListener("submit", function (event) {
    event.preventDefault();
    var code = pairInput.value.trim();
    if (code) {
      pair(code);
    }
  });

  sendForm.addEventListener("submit", function (event) {
    event.preventDefault();
    var text = sendInput.value;
    if (text.trim()) {
      sendInput.value = "";
      send(text);
    }
  });

  showPairing(true);
  run();
})();
