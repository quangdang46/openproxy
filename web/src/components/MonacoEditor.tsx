"use client";

// Self-hosted Monaco: @monaco-editor/react's loader defaults to the
// jsDelivr CDN, which breaks the translator page offline / behind a
// proxy (pageerror: Event). Bundle monaco-editor locally instead.
import * as monaco from "monaco-editor";
import Editor, { loader } from "@monaco-editor/react";
import EditorWorker from "monaco-editor/esm/vs/editor/editor.worker?worker";
import JsonWorker from "monaco-editor/esm/vs/language/json/json.worker?worker";

self.MonacoEnvironment = {
  getWorker(_workerId: string, label: string) {
    if (label === "json") return new JsonWorker();
    return new EditorWorker();
  },
};

loader.config({ monaco });

export default Editor;
