#!/bin/sh
# Acceptance-test load: 4 busy cores and ~16 GB resident memory (node image).
exec node -e '
const b=[]; for (let i=0;i<4;i++) b.push(Buffer.alloc(4*1024**3, 1));
console.log("16GB held");
const cp=require("child_process");
for (let i=0;i<3;i++) cp.spawn(process.execPath, ["-e","for(;;){}"], {stdio:"ignore"});
for(;;){}'
