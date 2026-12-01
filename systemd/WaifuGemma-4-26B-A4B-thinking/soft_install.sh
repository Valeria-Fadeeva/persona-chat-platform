#!/bin/bash

sudo cp -vf llama-small.service /etc/systemd/system/
sleep 5
sudo systemctl daemon-reload

echo "Finish!"
