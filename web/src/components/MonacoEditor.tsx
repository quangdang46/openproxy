"use client";

// Self-hosted Monaco: @monaco-editor/react's loader defaults to the
// jsDelivr CDN, which breaks the translator page offline / behind a
// proxy (pageerror: Event). Bundle monaco-editor locally instead.
//
// Slim import: the translator only edits json/plaintext, but
// `import * as monaco from "monaco-editor"` registers every basic
// language plus the css/html/typescript language services, emitting
// ~11 MB of worker/language chunks (ts.worker alone is 8.2 MB) that
// are never loaded. The side-effect imports below are monaco-editor
// 0.58's esm/vs/editor/editor.main.js import list minus the
// languages/definitions/* registrations and the css/html/typescript
// language features; json registration and all editor contrib
// features (find, folding, suggest, format, ...) are kept. Regenerate
// the list from editor.main.js when upgrading monaco-editor.
import * as monaco from "monaco-editor/editor/editor.api.js";
import "monaco-editor/languages/features/json/register.js";
import "monaco-editor/editor/contrib/anchorSelect/browser/anchorSelect.js";
import "monaco-editor/editor/contrib/bracketMatching/browser/bracketMatching.js";
import "monaco-editor/editor/contrib/caretOperations/browser/transpose.js";
import "monaco-editor/editor/contrib/clipboard/browser/clipboard.js";
import "monaco-editor/editor/contrib/codeAction/browser/codeActionContributions.js";
import "monaco-editor/editor/browser/widget/codeEditor/codeEditorWidget.js";
import "monaco-editor/editor/contrib/codelens/browser/codelensController.js";
// CSS is not reachable through monaco-editor's exports map (./* -> ./esm/vs/*.js)
import "../../node_modules/monaco-editor/esm/vs/base/browser/ui/codicons/codicon/codicon.css";
import "monaco-editor/editor/contrib/colorPicker/browser/colorPickerContribution.js";
import "monaco-editor/editor/contrib/comment/browser/comment.js";
import "monaco-editor/editor/contrib/contextmenu/browser/contextmenu.js";
import "monaco-editor/editor/contrib/cursorUndo/browser/cursorUndo.js";
import "monaco-editor/editor/browser/widget/diffEditor/diffEditor.contribution.js";
import "monaco-editor/editor/contrib/diffEditorBreadcrumbs/browser/contribution.js";
import "monaco-editor/editor/contrib/dnd/browser/dnd.js";
import "monaco-editor/editor/contrib/documentSymbols/browser/documentSymbols.js";
import "monaco-editor/editor/contrib/dropOrPasteInto/browser/dropIntoEditorContribution.js";
import "monaco-editor/features/find/register.js";
import "monaco-editor/editor/contrib/floatingMenu/browser/floatingMenu.contribution.js";
import "monaco-editor/editor/contrib/folding/browser/folding.js";
import "monaco-editor/editor/contrib/fontZoom/browser/fontZoom.js";
import "monaco-editor/editor/contrib/format/browser/formatActions.js";
import "monaco-editor/editor/contrib/gotoError/browser/gotoError.js";
import "monaco-editor/editor/standalone/browser/quickAccess/standaloneGotoLineQuickAccess.js";
import "monaco-editor/editor/contrib/gotoSymbol/browser/link/goToDefinitionAtPosition.js";
import "monaco-editor/editor/contrib/gpu/browser/gpuActions.js";
import "monaco-editor/editor/contrib/hover/browser/hoverContribution.js";
import "monaco-editor/editor/contrib/indentation/browser/indentation.js";
import "monaco-editor/editor/contrib/inlayHints/browser/inlayHintsContribution.js";
import "monaco-editor/editor/contrib/inlineCompletions/browser/inlineCompletions.contribution.js";
import "monaco-editor/editor/contrib/inlineProgress/browser/inlineProgress.js";
import "monaco-editor/editor/contrib/inPlaceReplace/browser/inPlaceReplace.js";
import "monaco-editor/editor/contrib/insertFinalNewLine/browser/insertFinalNewLine.js";
import "monaco-editor/editor/standalone/browser/inspectTokens/inspectTokens.js";
import "monaco-editor/editor/standalone/browser/iPadShowKeyboard/iPadShowKeyboard.js";
import "monaco-editor/editor/contrib/lineSelection/browser/lineSelection.js";
import "monaco-editor/editor/contrib/linesOperations/browser/linesOperations.js";
import "monaco-editor/editor/contrib/linkedEditing/browser/linkedEditing.js";
import "monaco-editor/editor/contrib/links/browser/links.js";
import "monaco-editor/editor/contrib/longLinesHelper/browser/longLinesHelper.js";
import "monaco-editor/editor/contrib/middleScroll/browser/middleScroll.contribution.js";
import "monaco-editor/editor/contrib/multicursor/browser/multicursor.js";
import "monaco-editor/editor/contrib/parameterHints/browser/parameterHints.js";
import "monaco-editor/editor/contrib/placeholderText/browser/placeholderText.contribution.js";
import "monaco-editor/editor/standalone/browser/quickAccess/standaloneCommandsQuickAccess.js";
import "monaco-editor/editor/standalone/browser/quickAccess/standaloneHelpQuickAccess.js";
import "monaco-editor/editor/standalone/browser/quickAccess/standaloneGotoSymbolQuickAccess.js";
import "monaco-editor/editor/contrib/readOnlyMessage/browser/contribution.js";
import "monaco-editor/editor/standalone/browser/referenceSearch/standaloneReferenceSearch.js";
import "monaco-editor/editor/contrib/rename/browser/rename.js";
import "monaco-editor/editor/contrib/sectionHeaders/browser/sectionHeaders.js";
import "monaco-editor/editor/contrib/semanticTokens/browser/viewportSemanticTokens.js";
import "monaco-editor/editor/contrib/smartSelect/browser/smartSelect.js";
import "monaco-editor/editor/contrib/snippet/browser/snippetController2.js";
import "monaco-editor/editor/contrib/stickyScroll/browser/stickyScrollContribution.js";
import "monaco-editor/editor/contrib/suggest/browser/suggestInlineCompletions.js";
import "monaco-editor/editor/standalone/browser/toggleHighContrast/toggleHighContrast.js";
import "monaco-editor/editor/contrib/toggleTabFocusMode/browser/toggleTabFocusMode.js";
import "monaco-editor/editor/contrib/tokenization/browser/tokenization.js";
import "monaco-editor/editor/contrib/unicodeHighlighter/browser/unicodeHighlighter.js";
import "monaco-editor/editor/contrib/unusualLineTerminators/browser/unusualLineTerminators.js";
import "monaco-editor/editor/contrib/wordHighlighter/browser/wordHighlighter.js";
import "monaco-editor/editor/contrib/wordOperations/browser/wordOperations.js";
import "monaco-editor/editor/contrib/wordPartOperations/browser/wordPartOperations.js";
import "monaco-editor/editor/browser/coreCommands.js";
import "monaco-editor/editor/contrib/caretOperations/browser/caretOperations.js";
import "monaco-editor/editor/contrib/dropOrPasteInto/browser/copyPasteContribution.js";
import "monaco-editor/editor/contrib/find/browser/findController.js";
import "monaco-editor/editor/contrib/gotoSymbol/browser/goToCommands.js";
import "monaco-editor/editor/contrib/gotoError/browser/markerSelectionStatus.js";
import "monaco-editor/editor/contrib/semanticTokens/browser/documentSemanticTokens.js";
import "monaco-editor/editor/contrib/structuralDiff/common/structuralDiff.contribution.js";
import "monaco-editor/editor/contrib/suggest/browser/suggestController.js";
import "monaco-editor/editor/common/standaloneStrings.js";
import "../../node_modules/monaco-editor/esm/vs/base/browser/ui/codicons/codicon/codicon-modifiers.css";
import { useEffect, useId, useState } from "react";
import Editor, { loader, type EditorProps } from "@monaco-editor/react";
import { onLocaleChange, translate } from "@/i18n/runtime";
import EditorWorker from "monaco-editor/editor/editor.worker?worker";
import JsonWorker from "monaco-editor/language/json/json.worker?worker";

self.MonacoEnvironment = {
  getWorker(_workerId: string, label: string) {
    if (label === "json") return new JsonWorker();
    return new EditorWorker();
  },
};

// editor.api is the full monaco namespace minus the css/html/typescript
// language-service exports the loader type expects; the translator only
// uses json/plaintext, which are registered above.
loader.config({ monaco: monaco as typeof import("monaco-editor") });

// The runtime i18n pass (src/i18n/runtime.ts) walks every text node
// and translatable attribute under <body> and keeps watching via
// MutationObserver. Monaco renders the user's document plus its own
// UI (find widget, suggest/hover, context menu, aria labels) inside
// the @monaco-editor/react wrapper <section>, so without an opt-out
// any editor line or label that happens to match a literal-map key
// would be rewritten in place and Monaco's own re-renders would keep
// fighting the observer. data-i18n-skip is the runtime's existing
// opt-out (hasI18nSkip checks the element and its ancestors for both
// text and attributes); wrapperProps is spread onto that wrapper
// section, so forcing it here covers the whole editor DOM for every
// caller. It is applied after the caller's wrapperProps so a caller
// cannot accidentally drop the skip.
export default function MonacoEditor(props: EditorProps) {
  // Keyboard/screen-reader bypass (aria residual): once focus enters
  // Monaco, Tab is captured for indentation (leaving needs the
  // undiscoverable Ctrl+M tab-focus toggle), so tabbing through a
  // page with an editor is a trap on the way to the controls after
  // it. Mirror the DashboardLayout skip-link pattern: a visually
  // hidden link before the editor, revealed on focus, jumping to a
  // tabIndex={-1} target right after it; the next Tab then lands on
  // whatever follows the editor. No left/top offsets: with no
  // positioned ancestor guaranteed, the link's static position
  // overlays the editor's top-left corner instead of some distant
  // ancestor's. The link names the editor from the caller's
  // options.ariaLabel (which labels Monaco's focusable textbox) so
  // several editors on one page stay distinguishable in a links
  // list. Both nodes sit outside the data-i18n-skip wrapper.
  //
  // i18n: the composed strings ("Skip past <step> editor", and the
  // caller's "<step> editor" ariaLabel) never match a literal-map
  // key by concatenation, so they stayed English in every locale —
  // the ariaLabel doubly so, since Monaco puts it on the textbox
  // inside the data-i18n-skip wrapper where the runtime pass will
  // not touch attributes. The full composed strings are core keys
  // (web/scripts/i18n-core-keys.json, translated in all locales;
  // web/tests/monacoAriaSkip.test.ts derives them from the
  // Translator steps and pins their presence), so route both
  // through translate() explicitly here. Re-render on locale change
  // so a switch re-translates the link text and pushes the new
  // ariaLabel into Monaco via updateOptions; the initial load also
  // notifies (RuntimeI18nProvider reloads on mount), and a mount
  // after that reads the already-loaded map at render.
  // useId() contains ":", valid in an id but awkward in a fragment
  // href, so strip it.
  const afterId = `monaco-after-${useId().replace(/:/g, "")}`;
  const label = props.options?.ariaLabel;
  const [, setLocaleTick] = useState(0);
  useEffect(
    () => onLocaleChange(() => setLocaleTick((tick) => tick + 1)),
    [],
  );
  return (
    <>
      <a
        href={`#${afterId}`}
        className="sr-only focus:not-sr-only focus:absolute focus:z-[90] focus:rounded-lg focus:bg-surface focus:px-4 focus:py-2 focus:text-sm focus:font-medium focus:text-ink focus:shadow-lg"
      >
        {label ? translate(`Skip past ${label}`) : translate("Skip past editor")}
      </a>
      <Editor
        {...props}
        options={
          label
            ? { ...props.options, ariaLabel: translate(label) }
            : props.options
        }
        wrapperProps={{ ...props.wrapperProps, "data-i18n-skip": "true" }}
      />
      <span id={afterId} tabIndex={-1} className="sr-only outline-none" />
    </>
  );
}
