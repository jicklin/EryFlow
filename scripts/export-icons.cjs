const fs = require('node:fs');
const path = require('node:path');
const sharp = require('sharp');
const directory = path.join(__dirname, '../assets/icons');
const render = (source, size) => sharp(source, { density: 512 }).resize(size, size).ensureAlpha();

async function main() {
  const artwork = fs.readFileSync(path.join(directory, 'eryflow.svg'));
  const status = fs.readFileSync(path.join(directory, 'status.svg'), 'utf8');
  await exportDock(artwork);
  if (process.argv.includes('--macos-only')) return;
  const sizes = [16, 32, 48, 64, 128, 256];
  const layers = await Promise.all(sizes.map(size => render(size < 48 ? Buffer.from(status.replaceAll('#141d2c', '#74edda')) : artwork, size).png().toBuffer()));
  const header = Buffer.alloc(6 + layers.length * 16);
  header.writeUInt16LE(1, 2); header.writeUInt16LE(layers.length, 4);
  let offset = header.length;
  layers.forEach((layer, index) => {
    const entry = 6 + index * 16;
    header[entry] = header[entry + 1] = sizes[index] % 256;
    header.writeUInt16LE(1, entry + 4); header.writeUInt16LE(32, entry + 6);
    header.writeUInt32LE(layer.length, entry + 8); header.writeUInt32LE(offset, entry + 12);
    offset += layer.length;
  });
  fs.writeFileSync(path.join(directory, 'EryFlow.ico'), Buffer.concat([header, ...layers]));
  fs.writeFileSync(path.join(directory, 'window.png'), layers[sizes.indexOf(64)]);
  fs.writeFileSync(path.join(directory, 'tray.png'), layers[sizes.indexOf(32)]);
  await render(Buffer.from(status), 32).png().toFile(path.join(directory, 'template.png'));
  await render(artwork, 512).png().toFile(path.join(directory, 'EryFlow.png'));
}

async function exportDock(artwork) {
  const chunks = [];
  for (const [kind,size] of [['icp4',16],['icp5',32],['icp6',64],['ic07',128],['ic08',256],['ic09',512],['ic10',1024]]) {
    const inset = Math.round(size * 0.085);
    const data = await render(artwork, size - 2 * inset).extend({top: inset, bottom: inset, left: inset, right: inset, background: '#00000000'}).png().toBuffer();
    if (size === 512) fs.writeFileSync(path.join(directory, 'dock.png'), data);
    const prefix = Buffer.alloc(8); prefix.write(kind); prefix.writeUInt32BE(8 + data.length,4); chunks.push(prefix,data);
  }
  const prefix = Buffer.alloc(8); prefix.write('icns'); prefix.writeUInt32BE(8 + chunks.reduce((total,chunk) => total + chunk.length,0),4);
  fs.writeFileSync(path.join(directory,'EryFlow.icns'),Buffer.concat([prefix,...chunks]));
}
main().catch(error => {console.error(error); process.exitCode = 1;});
