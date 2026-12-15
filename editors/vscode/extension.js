const { LanguageClient, TransportKind } = require('vscode-languageclient/node');

let client;

async function activate(context) {
    client = new LanguageClient(
        'opt-cells-dsl',
        'Opt Cells DSL',
        { command: context.asAbsolutePath('opt-cells-lsp.exe'), transport: TransportKind.stdio },
        { documentSelector: [{ scheme: 'file', language: 'opt-cells-dsl' }] }
    );
    await client.start();
}

function deactivate() {
    return client?.stop();
}

module.exports = { activate, deactivate };
